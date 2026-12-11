//! The part of a plain-text body a one-line preview should show.
//!
//! Feeds the stored snippet, which is what the thread list and the new-mail
//! notification display. Line structure matters here, so this runs before the
//! snippet collapses whitespace.

/// Inline-image placeholders removed, and the text cut where the signature or
/// the quoted earlier mail begins. Falls back to the uncut text when nothing
/// would remain, so a mail that is only a signature still shows something.
pub(crate) fn preview_body(text: &str) -> String {
    let text = strip_image_placeholders(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut has_content = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('>') {
            continue;
        }
        if has_content && ends_body(trimmed, lines.get(index + 1..).unwrap_or_default()) {
            break;
        }
        has_content |= !trimmed.is_empty();
        kept.push(line);
    }
    let preview = kept.join("\n");
    if preview.trim().is_empty() {
        text
    } else {
        preview
    }
}

/// Plain-text alternatives mark inline images as `[cid:image004.jpg@01DD…]`
/// (Outlook) or `[image: Logo]` (Gmail). In a preview they are noise.
fn strip_image_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find(']') {
            Some(end) if is_image_placeholder(&after[..end]) => rest = &after[end + 1..],
            _ => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_image_placeholder(inner: &str) -> bool {
    // Checked first: `find(']')` may have run far past the placeholder.
    if inner.len() > 300 || inner.contains('\n') {
        return false;
    }
    let lower = inner.to_ascii_lowercase();
    if let Some(id) = lower.strip_prefix("cid") {
        // Outlook writes `cid:` and, for some forwarded images, `cid<n>*…@…`.
        let id = id.strip_prefix(':').unwrap_or(id);
        return !id.is_empty()
            && !id.contains(char::is_whitespace)
            && (lower.starts_with("cid:") || id.contains('@'));
    }
    lower.starts_with("image:")
}

/// Whether `line` starts the signature, a mobile footer or the quoted mail.
fn ends_body(line: &str, following: &[&str]) -> bool {
    if line == "--" || line == "-- " {
        return true;
    }
    let lower = fold(line);
    if lower.len() >= 10 && lower.chars().all(|ch| ch == '_') {
        return true;
    }
    const SEPARATORS: [&str; 4] = [
        "-----original message-----",
        "-----urspruengliche nachricht-----",
        "---------- forwarded message",
        "---------- weitergeleitete nachricht",
    ];
    if SEPARATORS
        .iter()
        .any(|separator| lower.starts_with(separator))
    {
        return true;
    }
    if is_attribution(&lower, following.first().map(|next| fold(next))) {
        return true;
    }
    const FOOTERS: [&str; 4] = [
        "sent from my ",
        "sent from outlook",
        "get outlook for ",
        "gesendet von meinem ",
    ];
    if FOOTERS.iter().any(|footer| lower.starts_with(footer))
        || (lower.starts_with("von meinem ") && lower.ends_with(" gesendet"))
    {
        return true;
    }
    if (lower.starts_with("from:") || lower.starts_with("von:")) && quoted_header_follows(following)
    {
        return true;
    }
    is_closing(line)
}

/// Outlook quotes the earlier mail under a `From:`/`Sent:` header block.
fn quoted_header_follows(following: &[&str]) -> bool {
    following
        .iter()
        .map(|line| fold(line.trim()))
        .find(|line| !line.is_empty())
        .is_some_and(|line| {
            ["sent:", "gesendet:", "date:", "datum:"]
                .iter()
                .any(|field| line.starts_with(field))
        })
}

/// "Am 11.12.2026 um 10:00 schrieb Anna <a@example.com>:" or "On … wrote:",
/// which plain-text wrapping may have split over two lines.
fn is_attribution(line: &str, next: Option<String>) -> bool {
    let matches = |text: &str| {
        text.ends_with(':')
            && ((text.starts_with("am ") && text.contains(" schrieb"))
                || (text.starts_with("on ") && text.ends_with(" wrote:")))
    };
    matches(line) || next.is_some_and(|next| matches(&format!("{line} {next}")))
}

/// A valediction on its own line, optionally followed by a name:
/// "Viele Grüße", "Best regards,", "LG Torben", "Freundliche Grüße / Kind regards".
fn is_closing(line: &str) -> bool {
    const CLOSINGS: [&str; 34] = [
        "mit freundlichen gruessen",
        "mit freundlichem gruss",
        "mit besten gruessen",
        "freundliche gruesse",
        "freundlichen gruss",
        "viele gruesse",
        "vielen gruss",
        "beste gruesse",
        "besten gruss",
        "liebe gruesse",
        "lieben gruss",
        "herzliche gruesse",
        "herzlichen gruss",
        "schoene gruesse",
        "sonnige gruesse",
        "gruesse",
        "gruss",
        "lg",
        "vg",
        "mfg",
        "best regards",
        "kind regards",
        "warm regards",
        "kindest regards",
        "regards",
        "best wishes",
        "all the best",
        "best",
        "cheers",
        "sincerely",
        "yours sincerely",
        "yours truly",
        "thanks and regards",
        "many thanks and best regards",
    ];
    if line.chars().count() > 80 {
        return false;
    }
    // The longest closing wins: "Best regards" is not "Best" plus "regards".
    let Some(rest) = CLOSINGS
        .iter()
        .filter_map(|closing| strip_folded_prefix(line, closing))
        .min_by_key(|rest| rest.len())
    else {
        return false;
    };
    let rest = rest.trim().trim_start_matches([',', '!', '.']).trim();
    if rest.is_empty() || rest.starts_with(['/', '|']) {
        return true;
    }
    let words: Vec<&str> = rest
        .trim_end_matches([',', '.', '!'])
        .split_whitespace()
        .collect();
    // Names are capitalised, prose is not: "Grüße aus dem Urlaub, …" stays.
    words.len() <= 4
        && rest.chars().count() <= 40
        && !rest.chars().any(|ch| ch.is_ascii_digit())
        && words.iter().all(|word| {
            matches!(*word, "&" | "und" | "and" | "von" | "van" | "de")
                || word.chars().next().is_some_and(char::is_uppercase)
        })
}

/// What follows a prefix of `line` that folds to `closing`, in original casing.
fn strip_folded_prefix<'a>(line: &'a str, closing: &str) -> Option<&'a str> {
    let end = line
        .char_indices()
        .map(|(index, _)| index)
        .skip(1)
        .chain([line.len()])
        .find(|&end| fold(&line[..end]).len() >= closing.len())?;
    let rest = &line[end..];
    (fold(&line[..end]) == closing
        && (rest.is_empty() || rest.starts_with([',', ' ', '!', '.', '/', '|'])))
    .then_some(rest)
}

/// Lowercase with umlauts and ß spelled out, so "Grüße", "Grüsse" and
/// "Gruesse" compare equal.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.trim().chars().flat_map(char::to_lowercase) {
        match ch {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::preview_body;

    #[test]
    fn outlook_image_placeholders_and_the_signature_are_left_out() {
        let body = "Hi Torben,\r\n\r\nvielen Dank.\r\n\r\nFreundliche Grüße\r\n\r\nMike Vormann | Inhaber\r\n[cid56867*image004.jpg@01DD7B68.39CBDDA0]\r\nSEOSCHEUNE\r\nEcklöh 1 | 58339 Breckerfeld\r\nTelefon: +49(0)2338 - 873275";
        assert_eq!(preview_body(body), "Hi Torben,\n\nvielen Dank.\n");
    }

    #[test]
    fn placeholders_vanish_even_without_a_signature() {
        assert_eq!(
            preview_body("Siehe [cid:image001.png@01D0.1234] hier [image: Logo] und [Link]"),
            "Siehe  hier  und [Link]"
        );
        assert_eq!(preview_body("[cidade] bleibt"), "[cidade] bleibt");
    }

    #[test]
    fn closings_with_a_name_cut_but_prose_does_not() {
        assert_eq!(preview_body("Passt.\nLG Torben\nTel 123"), "Passt.");
        assert_eq!(preview_body("Passt.\nBest, Anna\n"), "Passt.");
        assert_eq!(
            preview_body("Passt.\nFreundliche Grüße / Kind regards\nX"),
            "Passt."
        );
        assert_eq!(
            preview_body("Passt.\nBest of luck with the launch.\nX"),
            "Passt.\nBest of luck with the launch.\nX"
        );
        assert_eq!(
            preview_body("Passt.\nGrüße aus dem Urlaub, wir sind zurück am 3.\nX"),
            "Passt.\nGrüße aus dem Urlaub, wir sind zurück am 3.\nX"
        );
    }

    #[test]
    fn quoted_mail_and_footers_are_cut() {
        assert_eq!(
            preview_body(
                "Ja.\n\nAm 11.12.2026 um 10:00 schrieb Torben Buck <t@example.com>:\n> Frage?"
            ),
            "Ja.\n"
        );
        assert_eq!(
            preview_body("Yes.\nOn Fri, Dec 11 Anna wrote:\n> Q"),
            "Yes."
        );
        assert_eq!(
            preview_body("Ok\n\nVon: Torben\nGesendet: Freitag\nAn: Mike"),
            "Ok\n"
        );
        assert_eq!(preview_body("Ok\nSent from my iPhone"), "Ok");
        assert_eq!(preview_body("Ok\n-- \nMike"), "Ok");
        assert_eq!(
            preview_body("Ok\n________________________________\nVon: X"),
            "Ok"
        );
        assert_eq!(preview_body("Von: Anna, Bern"), "Von: Anna, Bern");
    }

    #[test]
    fn a_body_that_is_only_signature_or_quote_is_kept() {
        assert_eq!(preview_body("Viele Grüße\nMike"), "Viele Grüße\nMike");
        assert_eq!(preview_body("> nur zitiert"), "> nur zitiert");
        assert_eq!(
            preview_body("---------- Forwarded message ---------\nFrom: A"),
            "---------- Forwarded message ---------\nFrom: A"
        );
    }
}
