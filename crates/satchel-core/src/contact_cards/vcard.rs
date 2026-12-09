//! vCard 2.1, 3.0 and 4.0 reading, 3.0 and 4.0 writing, and CSV export.
//!
//! Properties a card model has no field for (photos, IM handles, `X-` labels)
//! are kept verbatim in [`ParsedCard::extra`] so a write-back to a CardDAV
//! server does not strip what another client stored.

use super::{
    clean, normalize_birthday, normalize_kind, CardAddress, CardEmail, CardFields, CardPhone,
    Changes,
};

/// Bounds on what one import or one server answer may make the parser hold.
pub const MAX_CARDS_PER_FILE: usize = 50_000;
/// One logical line; a photo embedded as base64 is the usual large one.
pub const MAX_LINE_BYTES: usize = 1 << 20;
pub const MAX_CARD_BYTES: usize = 2 << 20;
pub const MAX_PROPERTIES_PER_CARD: usize = 2_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCard {
    pub uid: Option<String>,
    pub fields: CardFields,
    /// Unfolded lines of properties the model does not carry.
    pub extra: Vec<String>,
}

/// Cards read from a body, and what the bounds left out of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParseOutcome {
    pub cards: Vec<ParsedCard>,
    /// Cards dropped for a line, size or property count over the bound.
    pub oversized: usize,
    /// The file held more cards than [`MAX_CARDS_PER_FILE`].
    pub truncated: bool,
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
    /// The text before the value colon, with group and parameters.
    header: String,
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

enum Logical {
    Line(Vec<u8>),
    TooLong,
}

/// Unfolds a body one logical line at a time (RFC 6350 §3.2, and the 2.1
/// quoted-printable soft break). It works on bytes, so a charset is applied
/// per property rather than once for the whole file.
struct Unfolder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Unfolder<'a> {
    fn physical(&mut self) -> Option<&'a [u8]> {
        if self.pos >= self.data.len() {
            return None;
        }
        let rest = &self.data[self.pos..];
        let end = rest.iter().position(|byte| *byte == b'\n');
        let (line, advance) = match end {
            Some(end) => (&rest[..end], end + 1),
            None => (rest, rest.len()),
        };
        self.pos += advance;
        Some(line.strip_suffix(b"\r").unwrap_or(line))
    }
}

fn header_is_quoted_printable(line: &[u8]) -> bool {
    let header = line.split(|byte| *byte == b':').next().unwrap_or(line);
    header
        .windows(16)
        .any(|window| window.eq_ignore_ascii_case(b"QUOTED-PRINTABLE"))
}

impl Iterator for Unfolder<'_> {
    type Item = Logical;

    fn next(&mut self) -> Option<Logical> {
        let first = self.physical()?;
        let quoted_printable = header_is_quoted_printable(first);
        let mut line = first.to_vec();
        let mut too_long = line.len() > MAX_LINE_BYTES;
        loop {
            let continuation = if quoted_printable && line.last() == Some(&b'=') {
                line.pop();
                self.physical()
            } else if matches!(self.data.get(self.pos), Some(b' ' | b'\t')) {
                self.physical().map(|next| &next[1..])
            } else {
                None
            };
            let Some(next) = continuation else { break };
            if too_long || line.len() + next.len() > MAX_LINE_BYTES {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(next);
            }
        }
        Some(if too_long {
            Logical::TooLong
        } else {
            Logical::Line(line)
        })
    }
}

/// Parse every card of a `.vcf` body. Cards without any usable content are skipped.
pub fn parse_vcards(raw: &str) -> Vec<ParsedCard> {
    parse_vcards_bytes(raw.as_bytes()).cards
}

/// Parse a body as bytes, within the bounds. A card over a bound is skipped
/// and counted; the rest of the file is still read.
pub fn parse_vcards_bytes(data: &[u8]) -> ParseOutcome {
    let mut outcome = ParseOutcome::default();
    let mut current: Option<Vec<Line>> = None;
    let mut card_bytes = 0usize;
    let mut oversized = false;
    for logical in (Unfolder { data, pos: 0 }) {
        let line = match logical {
            Logical::TooLong => {
                oversized = true;
                continue;
            }
            Logical::Line(bytes) => {
                card_bytes += bytes.len();
                match parse_line(&bytes) {
                    Some(line) => line,
                    None => continue,
                }
            }
        };
        match (line.name.as_str(), line.value.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VCARD") => {
                current = Some(Vec::new());
                card_bytes = 0;
                oversized = false;
            }
            ("END", "VCARD") => {
                let lines = current.take();
                if oversized {
                    outcome.oversized += 1;
                } else if let Some(card) = lines.and_then(build_card) {
                    if outcome.cards.len() >= MAX_CARDS_PER_FILE {
                        outcome.truncated = true;
                        break;
                    }
                    outcome.cards.push(card);
                }
            }
            _ => {
                if let Some(lines) = current.as_mut() {
                    if card_bytes > MAX_CARD_BYTES || lines.len() >= MAX_PROPERTIES_PER_CARD {
                        oversized = true;
                        lines.clear();
                    } else if !oversized {
                        lines.push(line);
                    }
                }
            }
        }
    }
    outcome
}

fn parse_line(bytes: &[u8]) -> Option<Line> {
    let colon = value_colon(bytes)?;
    let header = String::from_utf8_lossy(&bytes[..colon]).into_owned();
    let value_bytes = &bytes[colon + 1..];
    let mut parts = split_unquoted(&header, ';').into_iter();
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
    let name = name.trim().to_ascii_uppercase();
    let (value, raw) = decode_value(&params, &header, value_bytes);
    Some(Line {
        name,
        header,
        params,
        value,
        raw,
    })
}

fn value_colon(line: &[u8]) -> Option<usize> {
    let mut quoted = false;
    for (index, byte) in line.iter().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b':' if !quoted => return Some(index),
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

/// The value as text, decoded with this property's own encoding and charset,
/// and the line to re-emit verbatim for a property the model does not carry.
fn decode_value(params: &[(String, String)], header: &str, bytes: &[u8]) -> (String, String) {
    let quoted_printable = params.iter().any(|(name, value)| {
        (name == "ENCODING" && value.eq_ignore_ascii_case("QUOTED-PRINTABLE"))
            || (value.is_empty() && name == "QUOTED-PRINTABLE")
    });
    let charset = params
        .iter()
        .find(|(name, _)| name == "CHARSET")
        .map(|(_, value)| value.trim_matches('"'))
        .filter(|label| !label.eq_ignore_ascii_case("utf-8"))
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()));
    let decoded: Vec<u8>;
    let bytes = if quoted_printable {
        decoded = decode_quoted_printable(bytes);
        &decoded[..]
    } else {
        bytes
    };
    let value = match charset {
        Some(encoding) => encoding.decode(bytes).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    };
    // A quoted-printable line stays ASCII, so it can be re-emitted as it was.
    let raw = if charset.is_some() && !quoted_printable {
        let header = split_unquoted(header, ';')
            .into_iter()
            .filter(|part| !part.trim().to_ascii_uppercase().starts_with("CHARSET"))
            .collect::<Vec<_>>()
            .join(";");
        format!("{header}:{value}")
    } else if quoted_printable {
        format!(
            "{header}:{}",
            String::from_utf8_lossy(&reencode_quoted_printable(&value, charset))
        )
    } else {
        format!("{header}:{value}")
    };
    (value, raw)
}

/// Quoted-printable text back to the bytes it was written in.
fn reencode_quoted_printable(
    value: &str,
    charset: Option<&'static encoding_rs::Encoding>,
) -> Vec<u8> {
    let bytes: Vec<u8> = match charset {
        Some(encoding) => encoding.encode(value).0.into_owned(),
        None => value.as_bytes().to_vec(),
    };
    let mut out = Vec::with_capacity(bytes.len());
    for byte in bytes {
        if byte == b'=' || !(0x20..0x80).contains(&byte) {
            out.extend_from_slice(format!("={byte:02X}").as_bytes());
        } else {
            out.push(byte);
        }
    }
    out
}

fn decode_quoted_printable(bytes: &[u8]) -> Vec<u8> {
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
    raw_components(value, separator)
        .iter()
        .map(|part| unescape(part))
        .collect()
}

/// Split on unescaped `separator`, keeping each part's escapes.
fn raw_components(value: &str, separator: char) -> Vec<String> {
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
            ch if ch == separator => parts.push(std::mem::take(&mut current)),
            ch => current.push(ch),
        }
    }
    parts.push(current);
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

fn birthday_text(version: VcardVersion, birthday: &str) -> String {
    // 3.0 writes the extended form, 4.0 the basic one (`--0501` without a year).
    match version {
        VcardVersion::V3 => birthday.to_owned(),
        VcardVersion::V4 => match birthday.strip_prefix("--") {
            Some(month_day) => format!("--{}", month_day.replace('-', "")),
            None => birthday.replace('-', ""),
        },
    }
}

fn email_line(version: VcardVersion, email: &CardEmail) -> String {
    format!(
        "EMAIL{}:{}",
        type_param(version, email.kind.as_deref(), email.primary),
        escape(&email.value)
    )
}

fn phone_line(version: VcardVersion, phone: &CardPhone) -> String {
    format!(
        "TEL{}:{}",
        type_param(version, phone.kind.as_deref(), false),
        escape(&phone.value)
    )
}

fn address_line(version: VcardVersion, address: &CardAddress) -> String {
    let part = |value: &Option<String>| escape(value.as_deref().unwrap_or(""));
    format!(
        "ADR{}:;;{};{};{};{};{}",
        type_param(version, address.kind.as_deref(), false),
        part(&address.street),
        part(&address.city),
        part(&address.region),
        part(&address.postal_code),
        part(&address.country),
    )
}

fn categories_line(categories: &[String]) -> String {
    format!(
        "CATEGORIES:{}",
        categories
            .iter()
            .map(|value| escape(value))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn finish(lines: &[String]) -> String {
    let mut out = lines
        .iter()
        .map(|line| {
            // A quoted-printable soft break is not a fold; leave such a line whole.
            if line
                .split(':')
                .next()
                .unwrap_or("")
                .to_ascii_uppercase()
                .contains("QUOTED-PRINTABLE")
            {
                line.clone()
            } else {
                fold(line)
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    out.push_str("\r\n");
    out
}

/// `extra` without a UID line. `write_vcard` writes the card's UID itself, and a
/// CardDAV card keeps its own in `extra`, so an export would carry it twice.
pub fn without_uid(extra: &[String]) -> Vec<String> {
    extra
        .iter()
        .filter(|line| {
            !line
                .split([':', ';'])
                .next()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("UID"))
        })
        .cloned()
        .collect()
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
        lines.push(format!("BDAY:{}", birthday_text(version, birthday)));
    }
    lines.extend(fields.emails.iter().map(|email| email_line(version, email)));
    lines.extend(fields.phones.iter().map(|phone| phone_line(version, phone)));
    lines.extend(
        fields
            .addresses
            .iter()
            .map(|address| address_line(version, address)),
    );
    if !fields.categories.is_empty() {
        lines.push(categories_line(&fields.categories));
    }
    if let Some(notes) = &fields.notes {
        lines.push(format!("NOTE:{}", escape(notes)));
    }
    lines.extend(extra.iter().cloned());
    lines.push("END:VCARD".to_owned());
    finish(&lines)
}

/// A header for a property whose value is rewritten as UTF-8 text: the old
/// `ENCODING` and `CHARSET` describe the bytes that are being replaced.
fn plain_header(header: &str) -> String {
    split_unquoted(header, ';')
        .into_iter()
        .enumerate()
        .filter(|(index, part)| {
            *index == 0
                || !matches!(
                    part.split_once('=')
                        .map_or(*part, |(key, _)| key)
                        .trim()
                        .to_ascii_uppercase()
                        .as_str(),
                    "ENCODING" | "CHARSET" | "QUOTED-PRINTABLE"
                )
        })
        .map(|(_, part)| part)
        .collect::<Vec<_>>()
        .join(";")
}

/// The header of a rewritten property: its group and the parameters that say
/// something other than the type, with the new type.
fn retyped(line: &Line, version: VcardVersion, kind: Option<&str>, primary: bool) -> String {
    let mut parts = split_unquoted(&line.header, ';').into_iter();
    let name = parts.next().unwrap_or_default().to_owned();
    let kept: String = parts
        .filter(|part| match part.split_once('=') {
            Some((key, _)) => !matches!(
                key.trim().to_ascii_uppercase().as_str(),
                "TYPE" | "PREF" | "ENCODING" | "CHARSET"
            ),
            None => false,
        })
        .map(|part| format!(";{part}"))
        .collect();
    format!("{name}{kept}{}", type_param(version, kind, primary))
}

/// The card as a server holds it, with only the changed groups replaced.
/// Everything else — structured name parts, organisation units, PO boxes,
/// photos, `X-` properties, the order of lines — stays as it was.
pub fn patch_vcard(raw: &str, base: &CardFields, fields: &CardFields) -> Option<String> {
    let changes = Changes::between(base, fields);
    let mut lines: Vec<Line> = Vec::new();
    let mut inside = false;
    for logical in (Unfolder {
        data: raw.as_bytes(),
        pos: 0,
    }) {
        let Logical::Line(bytes) = logical else {
            return None;
        };
        let Some(line) = parse_line(&bytes) else {
            continue;
        };
        match (line.name.as_str(), line.value.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VCARD") if !inside => inside = true,
            ("END", "VCARD") if inside => break,
            _ if inside => lines.push(line),
            _ => {}
        }
    }
    if !inside {
        return None;
    }
    let declared = lines
        .iter()
        .find(|line| line.name == "VERSION")
        .map(|line| line.value.trim().to_owned());
    let version = VcardVersion::parse(declared.as_deref());
    let legacy = declared.as_deref() == Some("2.1");
    let text = |line: String| -> String {
        // 2.1 has no default charset for non-ASCII text.
        match (legacy, line.split_once(':')) {
            (true, Some((header, value))) if !value.is_ascii() => {
                format!("{header};CHARSET=UTF-8:{value}")
            }
            _ => line,
        }
    };

    let mut out: Vec<String> = vec!["BEGIN:VCARD".to_owned()];
    let (mut fn_done, mut n_done, mut org_done, mut title_done) = (false, false, false, false);
    let (mut bday_done, mut note_done, mut cat_done) = (false, false, false);
    let (mut emails_done, mut phones_done, mut addresses_done) = (false, false, false);
    let existing_of =
        |name: &str| -> Vec<&Line> { lines.iter().filter(|line| line.name == name).collect() };

    // Lists: existing lines are kept when the item is unchanged, else rewritten.
    let email_lines = |out: &mut Vec<String>| {
        let old = existing_of("EMAIL");
        for email in &fields.emails {
            let found = old.iter().find(|line| {
                unescape(line.value.trim().trim_start_matches("mailto:"))
                    .eq_ignore_ascii_case(&email.value)
            });
            match found {
                Some(line) if line.kind() == email.kind && line.is_preferred() == email.primary => {
                    out.push(line.raw.clone());
                }
                Some(line) => out.push(text(format!(
                    "{}:{}",
                    retyped(line, version, email.kind.as_deref(), email.primary),
                    escape(&email.value)
                ))),
                None => out.push(text(email_line(version, email))),
            }
        }
    };
    let phone_lines = |out: &mut Vec<String>| {
        let old = existing_of("TEL");
        for phone in &fields.phones {
            let found = old
                .iter()
                .find(|line| unescape(line.value.trim().trim_start_matches("tel:")) == phone.value);
            match found {
                Some(line) if line.kind() == phone.kind => out.push(line.raw.clone()),
                Some(line) => out.push(text(format!(
                    "{}:{}",
                    retyped(line, version, phone.kind.as_deref(), false),
                    escape(&phone.value)
                ))),
                None => out.push(text(phone_line(version, phone))),
            }
        }
    };
    let address_lines = |out: &mut Vec<String>| {
        let old = existing_of("ADR");
        let stored: Vec<CardAddress> = old
            .iter()
            .map(|line| {
                let mut parts = raw_components(&line.value, ';');
                parts.resize(7, String::new());
                let part = |index: usize| super::clean(Some(unescape(&parts[index])));
                CardAddress {
                    kind: line.kind(),
                    street: part(2),
                    city: part(3),
                    region: part(4),
                    postal_code: part(5),
                    country: part(6),
                }
            })
            .collect();
        let pairs = super::pair_addresses(&stored, &base.addresses, &fields.addresses);
        for (address, pair) in fields.addresses.iter().zip(pairs) {
            let Some(line) = pair.and_then(|index| old.get(index)) else {
                out.push(text(address_line(version, address)));
                continue;
            };
            let mut parts = raw_components(&line.value, ';');
            parts.resize(7, String::new());
            let set = |value: &Option<String>| escape(value.as_deref().unwrap_or(""));
            parts[2] = set(&address.street);
            parts[3] = set(&address.city);
            parts[4] = set(&address.region);
            parts[5] = set(&address.postal_code);
            parts[6] = set(&address.country);
            let header = if line.kind() == address.kind {
                plain_header(&line.header)
            } else {
                retyped(line, version, address.kind.as_deref(), false)
            };
            out.push(text(format!("{header}:{}", parts.join(";"))));
        }
        // A line with nothing the editor shows (a PO box only) is not the user's to drop.
        for (line, address) in old.iter().zip(&stored) {
            if address.is_empty() {
                out.push(line.raw.clone());
            }
        }
    };

    for line in &lines {
        match line.name.as_str() {
            "FN" if changes.names && !fn_done => {
                fn_done = true;
                if let Some(label) = fields.label() {
                    out.push(text(format!("FN:{}", escape(&label))));
                }
            }
            "N" if changes.names && !n_done => {
                n_done = true;
                let mut parts = raw_components(&line.value, ';');
                parts.resize(parts.len().max(5), String::new());
                parts[0] = escape(fields.family_name.as_deref().unwrap_or(""));
                parts[1] = escape(fields.given_name.as_deref().unwrap_or(""));
                out.push(text(format!(
                    "{}:{}",
                    plain_header(&line.header),
                    parts.join(";")
                )));
            }
            "ORG" if changes.organization && !org_done => {
                org_done = true;
                let mut parts = raw_components(&line.value, ';');
                parts[0] = escape(fields.organization.as_deref().unwrap_or(""));
                if parts.iter().any(|part| !part.is_empty()) {
                    out.push(text(format!(
                        "{}:{}",
                        plain_header(&line.header),
                        parts.join(";")
                    )));
                }
            }
            "TITLE" if changes.organization && !title_done => {
                title_done = true;
                if let Some(title) = &fields.job_title {
                    out.push(text(format!(
                        "{}:{}",
                        plain_header(&line.header),
                        escape(title)
                    )));
                }
            }
            "BDAY" if changes.birthday && !bday_done => {
                bday_done = true;
                if let Some(birthday) = &fields.birthday {
                    out.push(format!("BDAY:{}", birthday_text(version, birthday)));
                }
            }
            "NOTE" if changes.notes && !note_done => {
                note_done = true;
                if let Some(notes) = &fields.notes {
                    out.push(text(format!(
                        "{}:{}",
                        plain_header(&line.header),
                        escape(notes)
                    )));
                }
            }
            "CATEGORIES" if changes.categories => {
                if !cat_done {
                    cat_done = true;
                    if !fields.categories.is_empty() {
                        out.push(text(categories_line(&fields.categories)));
                    }
                }
            }
            "EMAIL" if changes.emails => {
                if !emails_done {
                    emails_done = true;
                    email_lines(&mut out);
                }
            }
            "TEL" if changes.phones => {
                if !phones_done {
                    phones_done = true;
                    phone_lines(&mut out);
                }
            }
            "ADR" if changes.addresses => {
                if !addresses_done {
                    addresses_done = true;
                    address_lines(&mut out);
                }
            }
            _ => out.push(line.raw.clone()),
        }
    }
    // Groups the card had no line for yet.
    if changes.names && !fn_done {
        if let Some(label) = fields.label() {
            out.push(text(format!("FN:{}", escape(&label))));
        }
    }
    if changes.names && !n_done && (fields.family_name.is_some() || fields.given_name.is_some()) {
        out.push(text(format!(
            "N:{};{};;;",
            escape(fields.family_name.as_deref().unwrap_or("")),
            escape(fields.given_name.as_deref().unwrap_or(""))
        )));
    }
    if changes.organization && !org_done {
        if let Some(organization) = &fields.organization {
            out.push(text(format!("ORG:{}", escape(organization))));
        }
    }
    if changes.organization && !title_done {
        if let Some(title) = &fields.job_title {
            out.push(text(format!("TITLE:{}", escape(title))));
        }
    }
    if changes.birthday && !bday_done {
        if let Some(birthday) = &fields.birthday {
            out.push(format!("BDAY:{}", birthday_text(version, birthday)));
        }
    }
    if changes.notes && !note_done {
        if let Some(notes) = &fields.notes {
            out.push(text(format!("NOTE:{}", escape(notes))));
        }
    }
    if changes.categories && !cat_done && !fields.categories.is_empty() {
        out.push(text(categories_line(&fields.categories)));
    }
    if changes.emails && !emails_done {
        email_lines(&mut out);
    }
    if changes.phones && !phones_done {
        phone_lines(&mut out);
    }
    if changes.addresses && !addresses_done {
        address_lines(&mut out);
    }
    out.push("END:VCARD".to_owned());
    Some(finish(&out))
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

pub fn csv_header() -> String {
    format!("{}\r\n", CSV_HEADER.join(","))
}

pub fn write_csv<'a>(cards: impl IntoIterator<Item = &'a CardFields>) -> String {
    csv_header() + &csv_rows(cards)
}

/// The rows of a CSV export without its header, for writing a page at a time.
pub fn csv_rows<'a>(cards: impl IntoIterator<Item = &'a CardFields>) -> String {
    let mut out = String::new();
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
            groups: Vec::new(),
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

    #[test]
    fn an_oversized_line_or_card_is_counted_and_the_rest_of_the_file_still_imports() {
        let huge = "x".repeat(MAX_LINE_BYTES + 10);
        let file = format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Big\r\nNOTE:{huge}\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ok\r\nEND:VCARD\r\n"
        );
        let outcome = parse_vcards_bytes(file.as_bytes());
        assert_eq!(outcome.oversized, 1);
        assert_eq!(outcome.cards.len(), 1);
        assert_eq!(outcome.cards[0].fields.display_name.as_deref(), Some("Ok"));
    }

    #[test]
    fn a_card_with_too_many_properties_is_dropped_not_kept_half_read() {
        let mut file = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Many\r\n");
        for index in 0..=MAX_PROPERTIES_PER_CARD {
            file.push_str(&format!("X-P{index}:1\r\n"));
        }
        file.push_str("END:VCARD\r\n");
        let outcome = parse_vcards_bytes(file.as_bytes());
        assert_eq!((outcome.cards.len(), outcome.oversized), (0, 1));
    }

    #[test]
    fn more_cards_than_the_bound_are_reported_as_truncated() {
        let one = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:A\r\nEND:VCARD\r\n";
        let outcome = parse_vcards_bytes(one.repeat(MAX_CARDS_PER_FILE + 1).as_bytes());
        assert!(outcome.truncated);
        assert_eq!(outcome.cards.len(), MAX_CARDS_PER_FILE);
    }

    #[test]
    fn each_property_is_decoded_by_its_own_charset_from_bytes() {
        let mut file = b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ren\xe9\r\n".to_vec();
        file.extend_from_slice(
            b"NOTE;CHARSET=ISO-8859-1:caf\xe9\r\nORG:Caf\xc3\xa9\r\nEND:VCARD\r\n",
        );
        let card = parse_vcards_bytes(&file).cards.remove(0);
        assert_eq!(card.fields.notes.as_deref(), Some("café"));
        assert_eq!(card.fields.organization.as_deref(), Some("Café"));
    }

    #[test]
    fn the_uid_and_unknown_properties_survive_an_import_and_export() {
        let raw =
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:keep-me\r\nFN:Ada\r\nX-KEEP:1\r\nEND:VCARD\r\n";
        let card = parse_vcards_bytes(raw.as_bytes()).cards.remove(0);
        assert_eq!(card.uid.as_deref(), Some("keep-me"));
        let out = write_vcard(&card.fields, "keep-me", &card.extra, VcardVersion::V3);
        assert!(out.contains("UID:keep-me") && out.contains("X-KEEP:1"));
    }

    #[test]
    fn a_patch_touches_only_the_changed_group() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u\r\nFN:Ada\r\nN:Lovelace;Ada;Augusta;;\r\nORG:Engines;R&D\r\nADR;TYPE=home:;Flat 2;1 Square;London;;;UK\r\nNOTE:old\r\nEND:VCARD\r\n";
        let base = parse_vcards_bytes(raw.as_bytes()).cards.remove(0).fields;
        let mut next = base.clone();
        next.notes = Some("new".into());
        let out = patch_vcard(raw, &base, &next).unwrap();
        for kept in [
            "N:Lovelace;Ada;Augusta;;",
            "ORG:Engines;R&D",
            "Flat 2",
            "NOTE:new",
        ] {
            assert!(out.contains(kept), "{kept}: {out}");
        }
        assert!(!out.contains("NOTE:old"));
    }

    #[test]
    fn an_export_carries_the_uid_once() {
        let extra = vec![
            "UID:u-1".to_owned(),
            "X-KEEP:1".to_owned(),
            "uid;x=y:u-1".to_owned(),
        ];
        let out = write_vcard(&sample(), "u-1", &without_uid(&extra), VcardVersion::V3);
        assert_eq!(
            out.lines()
                .filter(|line| line.to_ascii_uppercase().starts_with("UID"))
                .count(),
            1
        );
        assert!(out.contains("X-KEEP:1"));
    }

    #[test]
    fn a_removed_first_address_does_not_hand_its_details_to_the_next() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u\r\nFN:Ada\r\nADR;TYPE=home:;;1 First St;A;;;\r\nADR;TYPE=work;X-LABEL=keep:;;2 Second St;B;;;\r\nEND:VCARD\r\n";
        let base = parse_vcards_bytes(raw.as_bytes()).cards.remove(0).fields;
        let mut next = base.clone();
        next.addresses.remove(0);
        let out = patch_vcard(raw, &base, &next).unwrap();
        assert!(out.contains("X-LABEL=keep"), "{out}");
        assert!(out.contains("2 Second St"));
        assert!(!out.contains("1 First St"));
        assert_eq!(out.matches("ADR").count(), 1);
    }

    #[test]
    fn a_po_box_only_address_survives_an_edit_of_another_address() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u\r\nFN:Ada\r\nADR;TYPE=work:Box 7;;;;;;\r\nADR;TYPE=home:;;1 Main St;Town;;;DE\r\nEND:VCARD\r\n";
        let base = parse_vcards_bytes(raw.as_bytes()).cards.remove(0).fields;
        assert_eq!(base.addresses.len(), 1, "the PO box has no editable form");
        let mut next = base.clone();
        next.addresses[0].city = Some("Village".into());
        let out = patch_vcard(raw, &base, &next).unwrap();
        assert!(out.contains("ADR;TYPE=work:Box 7;;;;;;"), "{out}");
        assert!(out.contains("Village") && !out.contains("Town"), "{out}");
        assert_eq!(out.matches("ADR").count(), 2);
    }

    #[test]
    fn a_rewritten_quoted_printable_property_is_written_as_plain_utf8() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u\r\nFN:Ada\r\nNOTE;ENCODING=QUOTED-PRINTABLE;CHARSET=UTF-8:Gate=3D42\r\nORG;ENCODING=QUOTED-PRINTABLE:Caf=C3=A9;Unit =3D 1\r\nTEL:+49 1\r\nEND:VCARD\r\n";
        let base = parse_vcards_bytes(raw.as_bytes()).cards.remove(0).fields;
        assert_eq!(base.notes.as_deref(), Some("Gate=42"));
        let mut next = base.clone();
        next.notes = Some("Gate=42 and more".into());
        next.organization = Some("Café AG".into());
        let out = patch_vcard(raw, &base, &next).unwrap();
        for line in out
            .lines()
            .filter(|l| l.starts_with("NOTE") || l.starts_with("ORG"))
        {
            let header = line.split(':').next().unwrap().to_ascii_uppercase();
            assert!(
                !header.contains("ENCODING") && !header.contains("CHARSET"),
                "{line}"
            );
        }
        assert!(out.contains("NOTE:Gate=42 and more"), "{out}");
        assert!(out.contains("ORG:Café AG;Unit = 1"), "{out}");
        // The parser reads back what was written.
        let back = parse_vcards_bytes(out.as_bytes()).cards.remove(0).fields;
        assert_eq!(back.notes.as_deref(), Some("Gate=42 and more"));
    }
}
