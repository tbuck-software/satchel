//! vCard 2.1, 3.0 and 4.0 reading, 3.0 and 4.0 writing, and CSV export.
//!
//! Properties a card model has no field for (photos, IM handles, `X-` labels)
//! are kept verbatim in [`ParsedCard::extra`] so a write-back to a CardDAV
//! server does not strip what another client stored.

use super::{
    clean, normalize_birthday, normalize_kind, CardAddress, CardEmail, CardFields, CardPhone,
};

/// Upper bound on cards read from one file, against a hostile or corrupt import.
pub const MAX_CARDS_PER_FILE: usize = 50_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCard {
    pub uid: Option<String>,
    pub fields: CardFields,
    /// Unfolded lines of properties the model does not carry.
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcardVersion {
    V3,
    V4,
}

impl VcardVersion {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("4.0") => Self::V4,
            _ => Self::V3,
        }
    }
    const fn as_str(self) -> &'static str {
        match self {
            Self::V3 => "3.0",
            Self::V4 => "4.0",
        }
    }
}

struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
    raw: String,
}

impl Line {
    fn param_values(&self, key: &str) -> Vec<String> {
        self.params
            .iter()
            .filter(|(name, _)| name == key)
            .flat_map(|(_, value)| value.split(','))
            .map(|value| value.trim().trim_matches('"').to_ascii_lowercase())
            .collect()
    }

    /// TYPE values from `TYPE=a,b`, bare 2.1 parameters and 4.0 `PREF=`.
    fn types(&self) -> Vec<String> {
        let mut types = self.param_values("TYPE");
        for (name, value) in &self.params {
            if value.is_empty() {
                types.push(name.to_ascii_lowercase());
            }
        }
        types
    }

    fn is_preferred(&self) -> bool {
        self.types().iter().any(|kind| kind == "pref")
            || self
                .params
                .iter()
                .any(|(name, value)| name == "PREF" && !value.is_empty())
    }

    fn kind(&self) -> Option<String> {
        self.types()
            .into_iter()
            .find(|kind| {
                !matches!(
                    kind.as_str(),
                    "pref" | "internet" | "voice" | "text" | "x400"
                )
            })
            .and_then(|kind| normalize_kind(Some(&kind)))
    }
}

/// Parse every card of a `.vcf` body. Cards without any usable content are skipped.
pub fn parse_vcards(raw: &str) -> Vec<ParsedCard> {
    let mut cards = Vec::new();
    let mut current: Option<Vec<Line>> = None;
    for logical in logical_lines(raw) {
        let Some(line) = parse_line(&logical) else {
            continue;
        };
        match (line.name.as_str(), line.value.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VCARD") => current = Some(Vec::new()),
            ("END", "VCARD") => {
                if let Some(lines) = current.take() {
                    if let Some(card) = build_card(lines) {
                        cards.push(card);
                        if cards.len() >= MAX_CARDS_PER_FILE {
                            break;
                        }
                    }
                }
            }
            _ => {
                if let Some(lines) = current.as_mut() {
                    lines.push(line);
                }
            }
        }
    }
    cards
}

/// Unfold lines (RFC 6350 §3.2) and join quoted-printable soft breaks (2.1).
fn logical_lines(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut soft_break = false;
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if soft_break {
            if let Some(previous) = out.last_mut() {
                previous.push_str(line);
                soft_break = previous.ends_with('=');
                if soft_break {
                    previous.pop();
                }
                continue;
            }
        }
        match (line.strip_prefix([' ', '\t']), out.last_mut()) {
            (Some(rest), Some(previous)) => previous.push_str(rest),
            _ => out.push(line.to_owned()),
        }
        if let Some(last) = out.last_mut() {
            let header = last.split(':').next().unwrap_or("").to_ascii_uppercase();
            if header.contains("QUOTED-PRINTABLE") && last.ends_with('=') {
                last.pop();
                soft_break = true;
            }
        }
    }
    out
}

fn parse_line(line: &str) -> Option<Line> {
    let (header, value) = split_at_value_colon(line)?;
    let mut parts = split_unquoted(header, ';').into_iter();
    let name_part = parts.next()?;
    // `item1.EMAIL` groups tie properties together; the group is not modelled.
    let name = name_part
        .rsplit_once('.')
        .map_or(name_part, |(_, name)| name);
    let params = parts
        .map(|part| match part.split_once('=') {
            Some((key, value)) => (key.trim().to_ascii_uppercase(), value.trim().to_owned()),
            None => (part.trim().to_ascii_uppercase(), String::new()),
        })
        .collect::<Vec<_>>();
    let mut line = Line {
        name: name.trim().to_ascii_uppercase(),
        params,
        value: value.to_owned(),
        raw: line.to_owned(),
    };
    decode_value(&mut line);
    Some(line)
}

fn split_at_value_colon(line: &str) -> Option<(&str, &str)> {
    let mut quoted = false;
    for (index, ch) in line.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some((&line[..index], &line[index + 1..])),
            _ => {}
        }
    }
    None
}

fn split_unquoted(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut from = 0;
    for (index, ch) in text.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ch if ch == separator && !quoted => {
                parts.push(&text[from..index]);
                from = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

/// Quoted-printable and CHARSET handling (2.1); other versions pass through.
fn decode_value(line: &mut Line) {
    let encoding = line
        .params
        .iter()
        .find(|(name, value)| {
            name == "ENCODING" || (value.is_empty() && name == "QUOTED-PRINTABLE")
        })
        .map(|(name, value)| {
            if name == "ENCODING" {
                value.to_ascii_uppercase()
            } else {
                name.clone()
            }
        });
    if encoding.as_deref() != Some("QUOTED-PRINTABLE") {
        return;
    }
    let charset = line
        .params
        .iter()
        .find(|(name, _)| name == "CHARSET")
        .map(|(_, value)| value.trim_matches('"').to_owned());
    let bytes = decode_quoted_printable(&line.value);
    line.value = match charset.as_deref() {
        Some(label) if !label.eq_ignore_ascii_case("utf-8") => {
            encoding_rs::Encoding::for_label(label.as_bytes())
                .map(|encoding| encoding.decode(&bytes).0.into_owned())
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    };
}

fn decode_quoted_printable(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'=' && index + 2 < bytes.len() {
            let hex = |byte: u8| (byte as char).to_digit(16);
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    out
}

/// Undo vCard text escapes. `split_components` callers split first.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Split on unescaped `separator`, unescaping each part.
fn components(value: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                current.push('\\');
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            ch if ch == separator => parts.push(unescape(&std::mem::take(&mut current))),
            ch => current.push(ch),
        }
    }
    parts.push(unescape(&current));
    parts
}

fn build_card(lines: Vec<Line>) -> Option<ParsedCard> {
    let mut card = ParsedCard::default();
    let mut formatted_name = None;
    for line in lines {
        match line.name.as_str() {
            "VERSION" | "PRODID" | "REV" => {}
            "UID" => card.uid = clean(Some(unescape(&line.value))),
            "FN" if formatted_name.is_none() => formatted_name = clean(Some(unescape(&line.value))),
            "N" => {
                let parts = components(&line.value, ';');
                card.fields.family_name = clean(parts.first().cloned());
                card.fields.given_name = clean(parts.get(1).cloned());
            }
            "ORG" => {
                card.fields.organization = clean(components(&line.value, ';').into_iter().next());
            }
            "TITLE" => card.fields.job_title = clean(Some(unescape(&line.value))),
            "BDAY" => card.fields.birthday = normalize_birthday(&unescape(&line.value)),
            "NOTE" => card.fields.notes = clean(Some(unescape(&line.value))),
            "CATEGORIES" => card.fields.categories.extend(
                components(&line.value, ',')
                    .into_iter()
                    .filter_map(|value| clean(Some(value))),
            ),
            "EMAIL" => {
                let value = unescape(line.value.trim().trim_start_matches("mailto:"));
                card.fields.emails.push(CardEmail {
                    value,
                    kind: line.kind(),
                    primary: line.is_preferred(),
                });
            }
            "TEL" => {
                let value = unescape(line.value.trim().trim_start_matches("tel:"));
                card.fields.phones.push(CardPhone {
                    value,
                    kind: line.kind(),
                });
            }
            "ADR" => {
                let parts = components(&line.value, ';');
                let part = |index: usize| clean(parts.get(index).cloned());
                card.fields.addresses.push(CardAddress {
                    kind: line.kind(),
                    street: part(2),
                    city: part(3),
                    region: part(4),
                    postal_code: part(5),
                    country: part(6),
                });
            }
            _ => card.extra.push(line.raw),
        }
    }
    card.fields.display_name = formatted_name;
    card.fields = card.fields.normalized();
    // A card with no name and no address cannot be shown or matched.
    if card.fields.label().is_none() && card.fields.emails.is_empty() {
        return None;
    }
    Some(card)
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            ch => out.push(ch),
        }
    }
    out
}

/// Fold at 75 octets without splitting a UTF-8 sequence (RFC 6350 §3.2).
fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / 70 * 3);
    let mut octets = 0;
    for ch in line.chars() {
        let width = ch.len_utf8();
        if octets + width > 75 {
            out.push_str("\r\n ");
            octets = 1;
        }
        out.push(ch);
        octets += width;
    }
    out
}

fn type_param(version: VcardVersion, kind: Option<&str>, primary: bool) -> String {
    let kind = kind.map(|kind| match kind {
        "mobile" => "cell",
        other => other,
    });
    match (version, kind, primary) {
        (_, None, false) => String::new(),
        (VcardVersion::V3, kind, primary) => {
            let mut types: Vec<&str> = kind.into_iter().collect();
            if primary {
                types.push("pref");
            }
            format!(";TYPE={}", types.join(","))
        }
        (VcardVersion::V4, kind, primary) => {
            let mut out = kind.map(|kind| format!(";TYPE={kind}")).unwrap_or_default();
            if primary {
                out.push_str(";PREF=1");
            }
            out
        }
    }
}

/// One card as a vCard. `extra` lines are re-emitted untouched.
pub fn write_vcard(
    fields: &CardFields,
    uid: &str,
    extra: &[String],
    version: VcardVersion,
) -> String {
    let mut lines = vec![
        "BEGIN:VCARD".to_owned(),
        format!("VERSION:{}", version.as_str()),
        format!("UID:{}", escape(uid)),
    ];
    let label = fields.label().unwrap_or_default();
    lines.push(format!("FN:{}", escape(&label)));
    lines.push(format!(
        "N:{};{};;;",
        escape(fields.family_name.as_deref().unwrap_or("")),
        escape(fields.given_name.as_deref().unwrap_or(""))
    ));
    if let Some(organization) = &fields.organization {
        lines.push(format!("ORG:{}", escape(organization)));
    }
    if let Some(title) = &fields.job_title {
        lines.push(format!("TITLE:{}", escape(title)));
    }
    if let Some(birthday) = &fields.birthday {
        // 3.0 writes the extended form, 4.0 the basic one (`--0501` without a year).
        let birthday = match version {
            VcardVersion::V3 => birthday.clone(),
            VcardVersion::V4 => match birthday.strip_prefix("--") {
                Some(month_day) => format!("--{}", month_day.replace('-', "")),
                None => birthday.replace('-', ""),
            },
        };
        lines.push(format!("BDAY:{birthday}"));
    }
    for email in &fields.emails {
        lines.push(format!(
            "EMAIL{}:{}",
            type_param(version, email.kind.as_deref(), email.primary),
            escape(&email.value)
        ));
    }
    for phone in &fields.phones {
        lines.push(format!(
            "TEL{}:{}",
            type_param(version, phone.kind.as_deref(), false),
            escape(&phone.value)
        ));
    }
    for address in &fields.addresses {
        let part = |value: &Option<String>| escape(value.as_deref().unwrap_or(""));
        lines.push(format!(
            "ADR{}:;;{};{};{};{};{}",
            type_param(version, address.kind.as_deref(), false),
            part(&address.street),
            part(&address.city),
            part(&address.region),
            part(&address.postal_code),
            part(&address.country),
        ));
    }
    if !fields.categories.is_empty() {
        lines.push(format!(
            "CATEGORIES:{}",
            fields
                .categories
                .iter()
                .map(|value| escape(value))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    if let Some(notes) = &fields.notes {
        lines.push(format!("NOTE:{}", escape(notes)));
    }
    lines.extend(extra.iter().cloned());
    lines.push("END:VCARD".to_owned());
    let mut out = lines
        .iter()
        .map(|line| fold(line))
        .collect::<Vec<_>>()
        .join("\r\n");
    out.push_str("\r\n");
    out
}

/// A neutral spreadsheet cell: leading formula characters are defused so a
/// contact named `=HYPERLINK(...)` does not run when the file is opened.
fn csv_cell(value: &str) -> String {
    let defused = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if defused.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", defused.replace('"', "\"\""))
    } else {
        defused
    }
}

pub const CSV_HEADER: [&str; 11] = [
    "Name",
    "Given name",
    "Family name",
    "Organization",
    "Job title",
    "Birthday",
    "Emails",
    "Phones",
    "Addresses",
    "Categories",
    "Notes",
];

pub fn write_csv<'a>(cards: impl IntoIterator<Item = &'a CardFields>) -> String {
    let mut out = CSV_HEADER.join(",");
    out.push_str("\r\n");
    for card in cards {
        let addresses = card
            .addresses
            .iter()
            .map(|address| {
                [
                    &address.street,
                    &address.city,
                    &address.region,
                    &address.postal_code,
                    &address.country,
                ]
                .iter()
                .filter_map(|part| part.as_deref())
                .collect::<Vec<_>>()
                .join(", ")
            })
            .collect::<Vec<_>>()
            .join(" | ");
        let cells = [
            card.label().unwrap_or_default(),
            card.given_name.clone().unwrap_or_default(),
            card.family_name.clone().unwrap_or_default(),
            card.organization.clone().unwrap_or_default(),
            card.job_title.clone().unwrap_or_default(),
            card.birthday.clone().unwrap_or_default(),
            card.emails
                .iter()
                .map(|email| email.value.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            card.phones
                .iter()
                .map(|phone| phone.value.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            addresses,
            card.categories.join("; "),
            card.notes.clone().unwrap_or_default(),
        ];
        out.push_str(
            &cells
                .iter()
                .map(|cell| csv_cell(cell))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> CardFields {
        CardFields {
            display_name: Some("Dr. Ada Lovelace, FRS".into()),
            given_name: Some("Ada".into()),
            family_name: Some("Lovelace".into()),
            organization: Some("Analytical; Engines".into()),
            job_title: Some("Programmer".into()),
            birthday: Some("1815-12-10".into()),
            notes: Some("Line one\nLine two, with; punctuation \\ backslash".into()),
            emails: vec![
                CardEmail {
                    value: "ada@example.test".into(),
                    kind: Some("work".into()),
                    primary: true,
                },
                CardEmail {
                    value: "ada.home@example.test".into(),
                    kind: Some("home".into()),
                    primary: false,
                },
            ],
            phones: vec![
                CardPhone {
                    value: "+44 20 7946 0000".into(),
                    kind: Some("work".into()),
                },
                CardPhone {
                    value: "+44 7700 900123".into(),
                    kind: Some("mobile".into()),
                },
            ],
            addresses: vec![CardAddress {
                kind: Some("home".into()),
                street: Some("12 St James's Square".into()),
                city: Some("London".into()),
                region: None,
                postal_code: Some("SW1Y 4JH".into()),
                country: Some("UK".into()),
            }],
            categories: vec!["Friends".into(), "Pioneers".into()],
        }
    }

    #[test]
    fn a_card_survives_a_round_trip_in_both_versions() {
        for version in [VcardVersion::V3, VcardVersion::V4] {
            let text = write_vcard(&sample(), "uid-1", &[], version);
            let parsed = parse_vcards(&text);
            assert_eq!(parsed.len(), 1, "{version:?}");
            assert_eq!(parsed[0].uid.as_deref(), Some("uid-1"));
            assert_eq!(parsed[0].fields, sample().normalized(), "{version:?}");
        }
    }

    #[test]
    fn long_lines_fold_at_75_octets_without_splitting_characters() {
        let mut fields = sample();
        fields.notes = Some("Grüße aus Köln ".repeat(30));
        let text = write_vcard(&fields, "uid", &[], VcardVersion::V3);
        for line in text.split("\r\n") {
            assert!(line.len() <= 75, "{} octets: {line}", line.len());
        }
        assert_eq!(
            parse_vcards(&text)[0].fields.notes,
            fields.normalized().notes
        );
    }

    #[test]
    fn several_cards_in_one_file_and_folded_input_are_read() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Thomas \r\n Buck\r\nEMAIL;TYPE=INTERNET,WORK:TBuck@example.test\r\nEND:VCARD\r\n\
                   BEGIN:VCARD\nVERSION:4.0\nFN:Second\nEMAIL;PREF=1:second@example.test\nTEL;VALUE=uri;TYPE=cell:tel:+49 1\nEND:VCARD\n";
        let cards = parse_vcards(raw);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].fields.display_name.as_deref(), Some("Thomas Buck"));
        assert_eq!(cards[0].fields.emails[0].value, "tbuck@example.test");
        assert_eq!(cards[0].fields.emails[0].kind.as_deref(), Some("work"));
        assert_eq!(cards[1].fields.phones[0].value, "+49 1");
        assert_eq!(cards[1].fields.phones[0].kind.as_deref(), Some("mobile"));
    }

    #[test]
    fn quoted_printable_and_charsets_from_vcard_2_1_are_decoded() {
        let raw = "BEGIN:VCARD\nVERSION:2.1\nFN;ENCODING=QUOTED-PRINTABLE;CHARSET=UTF-8:J=C3=BCrgen M=C3=BCller\n\
                   N;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:M=FCller;J=FCrgen\n\
                   NOTE;ENCODING=QUOTED-PRINTABLE:eins=0D=0A=\n zwei\n\
                   EMAIL;WORK;INTERNET:j@example.test\nEND:VCARD\n";
        let card = &parse_vcards(raw)[0];
        assert_eq!(card.fields.display_name.as_deref(), Some("Jürgen Müller"));
        assert_eq!(card.fields.family_name.as_deref(), Some("Müller"));
        assert_eq!(card.fields.given_name.as_deref(), Some("Jürgen"));
        assert_eq!(card.fields.notes.as_deref(), Some("eins\r\n zwei".trim()));
        assert_eq!(card.fields.emails[0].kind.as_deref(), Some("work"));
    }

    #[test]
    fn unknown_properties_are_kept_and_written_back() {
        let raw = "BEGIN:VCARD\nVERSION:3.0\nFN:X\nEMAIL:x@example.test\nX-CUSTOM;FOO=bar:keep me\nPHOTO;ENCODING=b;TYPE=JPEG:AAAA\nEND:VCARD\n";
        let card = &parse_vcards(raw)[0];
        assert_eq!(card.extra.len(), 2);
        let out = write_vcard(&card.fields, "u", &card.extra, VcardVersion::V3);
        assert!(out.contains("X-CUSTOM;FOO=bar:keep me\r\n"));
        assert!(out.contains("PHOTO;ENCODING=b;TYPE=JPEG:AAAA\r\n"));
    }

    #[test]
    fn a_card_with_neither_name_nor_address_is_skipped() {
        assert!(parse_vcards("BEGIN:VCARD\nVERSION:3.0\nTEL:123\nEND:VCARD\n").is_empty());
    }

    #[test]
    fn csv_quotes_cells_and_defuses_formulas() {
        let mut fields = sample();
        fields.display_name = Some("=HYPERLINK(\"http://evil.test\")".into());
        let csv = write_csv([&fields]);
        let rows: Vec<&str> = csv.split("\r\n").collect();
        assert_eq!(rows[0], CSV_HEADER.join(","));
        assert!(
            rows[1].starts_with("\"'=HYPERLINK(\"\"http://evil.test\"\")\""),
            "{}",
            rows[1]
        );
        assert!(rows[1].contains("ada@example.test; ada.home@example.test"));
    }
}
