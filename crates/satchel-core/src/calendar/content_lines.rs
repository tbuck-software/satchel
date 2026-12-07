//! iCalendar content-line reading shared by the invite, task, availability and
//! CalDAV code. Every input here is untrusted text from a received mail or a
//! server, so nothing slices by a byte offset it did not find itself.

/// Unfold RFC 5545 §3.1 continuation lines into one entry per content line.
/// Blank lines are dropped; a continuation with nothing to continue starts a line.
pub(crate) fn unfold_lines(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        // A space or tab is one byte, so `[1..]` is on a char boundary.
        match (line.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(rest), Some(previous)) => previous.push_str(rest),
            _ if !line.is_empty() => out.push(line.to_string()),
            _ => {}
        }
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_spaces_tabs_and_crlf() {
        assert_eq!(
            unfold_lines("A:1\r\n 2\r\n\t3\r\nB:x\r\n\r\nC:y\r"),
            ["A:123", "B:x", "C:y"]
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
}
