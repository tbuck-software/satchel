//! iCalendar content-line reading shared by the invite, task, availability and
//! CalDAV code. Every input here is untrusted text from a received mail or a
//! server, so nothing slices by a byte offset it did not find itself.

/// Unfold RFC 5545 §3.1 continuation lines into one entry per content line.
/// An empty line is an entry of its own and ends the line before it, so an
/// indented line after it is never glued onto the previous property.
pub(crate) fn unfold_lines(raw: &str) -> Vec<String> {
    unfold(raw, false)
}

/// Like [`unfold_lines`], but empty lines vanish and a continuation after one
/// continues the line before it (what the VTODO reader always did).
pub(crate) fn unfold_lines_skipping_blank(raw: &str) -> Vec<String> {
    unfold(raw, true)
}

fn unfold(raw: &str, skip_blank: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if skip_blank && line.is_empty() {
            continue;
        }
        // A space or tab is one byte, so stripping it stays on a char boundary.
        match (line.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(rest), Some(previous)) => previous.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// Deepest BEGIN/END nesting accepted. Real calendars reach 3
/// (VCALENDAR > VEVENT > VALARM, VCALENDAR > VTIMEZONE > STANDARD).
pub(crate) const MAX_COMPONENT_DEPTH: usize = 8;
/// Most unfolded content lines accepted in one calendar.
pub(crate) const MAX_CONTENT_LINES: usize = 50_000;

/// Whether untrusted calendar text is small and shallow enough to hand to a
/// recursive parser: the `icalendar` crate recurses once per nested
/// component without a limit, and a stack overflow aborts the whole process.
pub(crate) fn within_parse_limits(raw: &str) -> bool {
    let mut depth = 0_usize;
    let mut lines = 0_usize;
    for line in unfold_lines(raw) {
        lines += 1;
        if lines > MAX_CONTENT_LINES {
            return false;
        }
        let line = line.trim_start();
        let Some(head) = line.get(..6) else { continue };
        if head.eq_ignore_ascii_case("BEGIN:") {
            depth += 1;
            if depth > MAX_COMPONENT_DEPTH {
                return false;
            }
        } else if line
            .get(..4)
            .is_some_and(|h| h.eq_ignore_ascii_case("END:"))
        {
            depth = depth.saturating_sub(1);
        }
    }
    true
}

/// Byte offset of the `:` that ends the name and parameters; quoted
/// parameter values may contain colons.
pub(crate) fn value_separator(line: &str) -> Option<usize> {
    let mut quoted = false;
    line.char_indices().find_map(|(index, ch)| {
        if ch == '"' {
            quoted = !quoted;
        }
        (ch == ':' && !quoted).then_some(index)
    })
}

/// A content line as `(name and parameters, value)`, split at the first colon
/// outside quotes.
pub(crate) fn split_header_value(line: &str) -> Option<(&str, &str)> {
    let at = value_separator(line)?;
    Some((&line[..at], &line[at + 1..]))
}

/// The `;`-separated parts of a header (name first), ignoring `;` inside quotes.
pub(crate) fn split_header_parts(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut from = 0;
    for (index, ch) in header.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&header[from..index]);
                from = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[from..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_spaces_tabs_and_crlf() {
        assert_eq!(
            unfold_lines("A:1\r\n 2\r\n\t3\r\nB:x\r\n\r\nC:y\r"),
            ["A:123", "B:x", "", "C:y"]
        );
    }

    #[test]
    fn a_blank_line_ends_the_line_before_it() {
        let raw = "SUMMARY:Title\r\n\r\n indented\r\nX:1";
        assert_eq!(unfold_lines(raw), ["SUMMARY:Title", "indented", "X:1"]);
        assert_eq!(
            unfold_lines_skipping_blank(raw),
            ["SUMMARY:Titleindented", "X:1"]
        );
    }

    #[test]
    fn unfolds_multibyte_text_without_slicing_inside_it() {
        assert_eq!(
            unfold_lines("S:Gr\u{fc}\r\n \u{fc}\u{df}e"),
            ["S:Gr\u{fc}\u{fc}\u{df}e"]
        );
        assert_eq!(unfold_lines("\u{e9}:x\n y"), ["\u{e9}:xy"]);
    }

    #[test]
    fn a_leading_continuation_is_kept_as_a_line() {
        assert_eq!(unfold_lines(" a\nb"), [" a", "b"]);
    }

    #[test]
    fn separator_skips_quoted_colons_and_survives_multibyte_text() {
        let line = "ATTENDEE;CN=\"a:b\u{fc}\":mailto:x@y";
        let at = value_separator(line).unwrap();
        assert_eq!(&line[at..], ":mailto:x@y");
        assert_eq!(value_separator("no separator \u{fc}"), None);
    }

    #[test]
    fn header_split_keeps_quoted_colons_and_semicolons() {
        let line = "ORGANIZER;CN=\"Support: Europe; EMEA\":mailto:s@x.example";
        let (header, value) = split_header_value(line).unwrap();
        assert_eq!(value, "mailto:s@x.example");
        assert_eq!(
            split_header_parts(header),
            ["ORGANIZER", "CN=\"Support: Europe; EMEA\""]
        );
        assert_eq!(split_header_value("NOCOLON"), None);
    }

    fn nested(depth: usize) -> String {
        let mut text = String::new();
        for _ in 0..depth {
            text.push_str("BEGIN:X-LEVEL\r\n");
        }
        for _ in 0..depth {
            text.push_str("END:X-LEVEL\r\n");
        }
        text
    }

    #[test]
    fn nesting_is_accepted_up_to_the_limit_and_rejected_one_deeper() {
        assert!(within_parse_limits(&nested(MAX_COMPONENT_DEPTH)));
        assert!(!within_parse_limits(&nested(MAX_COMPONENT_DEPTH + 1)));
        assert!(!within_parse_limits(&nested(100_000)));
    }

    #[test]
    fn begin_lines_hidden_in_folds_and_lower_case_still_count() {
        let deep = "begin:a\r\n".repeat(MAX_COMPONENT_DEPTH + 1);
        assert!(!within_parse_limits(&deep));
        let folded = "BEGIN:A\r\nBEGIN\r\n :B\r\n".repeat(MAX_COMPONENT_DEPTH);
        assert!(!within_parse_limits(&folded));
    }

    #[test]
    fn line_count_is_capped_and_multibyte_lines_do_not_panic() {
        let lines = "X-A:1\r\n".repeat(MAX_CONTENT_LINES);
        assert!(within_parse_limits(&lines));
        assert!(!within_parse_limits(&format!("{lines}X-A:1\r\n")));
        assert!(within_parse_limits("\u{e9}\u{e9}\u{e9}\r\nBEGI\u{e9}:x"));
    }
}
