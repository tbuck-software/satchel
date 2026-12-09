//! Address-book cards: the portable contact content behind provider
//! write-back, vCard and CSV.
//!
//! `db::contacts` keeps one row per e-mail address for ranking and
//! autocomplete. A card is the person behind one or more of those rows.

pub mod groups;
pub mod remote;
pub mod sync;
pub mod vcard;
pub mod writeback;

#[cfg(test)]
mod writeback_tests;

use serde::{Deserialize, Serialize};

/// Where a card lives. `Local` cards never leave the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardProvider {
    Local,
    Google,
    Graph,
    Carddav,
}

impl CardProvider {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Google => "google",
            Self::Graph => "graph",
            Self::Carddav => "carddav",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "google" => Some(Self::Google),
            "graph" => Some(Self::Graph),
            "carddav" => Some(Self::Carddav),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/contact_cards/", optional_fields = nullable))]
pub struct CardEmail {
    pub value: String,
    pub kind: Option<String>,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/contact_cards/", optional_fields = nullable))]
pub struct CardPhone {
    pub value: String,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/contact_cards/", optional_fields = nullable))]
pub struct CardAddress {
    pub kind: Option<String>,
    pub street: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
}

impl CardAddress {
    pub fn is_empty(&self) -> bool {
        [
            &self.street,
            &self.city,
            &self.region,
            &self.postal_code,
            &self.country,
        ]
        .iter()
        .all(|part| part.is_none())
    }
}

/// What a user edits and a provider stores.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/contact_cards/", optional_fields = nullable))]
pub struct CardFields {
    pub display_name: Option<String>,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub organization: Option<String>,
    pub job_title: Option<String>,
    /// `YYYY-MM-DD`, or `--MM-DD` when the year is unknown.
    pub birthday: Option<String>,
    pub notes: Option<String>,
    #[serde(default)]
    pub emails: Vec<CardEmail>,
    #[serde(default)]
    pub phones: Vec<CardPhone>,
    #[serde(default)]
    pub addresses: Vec<CardAddress>,
    #[serde(default)]
    pub categories: Vec<String>,
    /// Google contact groups the card is in, by resource name; sorted.
    #[serde(default)]
    pub groups: Vec<String>,
}

/// Which groups of a card differ between two states. A provider write sends
/// only these, so an edit of one field cannot rewrite what it did not touch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changes {
    pub names: bool,
    pub emails: bool,
    pub phones: bool,
    pub organization: bool,
    pub birthday: bool,
    pub addresses: bool,
    pub notes: bool,
    pub categories: bool,
    pub groups: bool,
}

impl Changes {
    pub fn between(base: &CardFields, now: &CardFields) -> Self {
        Self {
            names: base.display_name != now.display_name
                || base.given_name != now.given_name
                || base.family_name != now.family_name,
            emails: base.emails != now.emails,
            phones: base.phones != now.phones,
            organization: base.organization != now.organization || base.job_title != now.job_title,
            birthday: base.birthday != now.birthday,
            addresses: base.addresses != now.addresses,
            notes: base.notes != now.notes,
            categories: base.categories != now.categories,
            groups: base.groups != now.groups,
        }
    }

    pub fn none(self) -> bool {
        self == Self::default()
    }
}

/// Limits a provider has that the editor cannot show; checked before an edit
/// is accepted, so a save never succeeds locally and fails on the server.
pub fn validate_for_provider(provider: CardProvider, fields: &CardFields) -> Result<(), String> {
    if provider != CardProvider::Graph {
        return Ok(());
    }
    if fields.emails.len() > remote::GRAPH_MAX_EMAILS {
        return Err("backend.errors.contactGraphEmailLimit".into());
    }
    // Home, work and other hold one address each; an untyped one takes a free slot.
    let mut taken = [false; 3];
    let mut untyped = 0;
    for address in &fields.addresses {
        match address.kind.as_deref() {
            Some("home") if !taken[0] => taken[0] = true,
            Some("work") if !taken[1] => taken[1] = true,
            Some("other") if !taken[2] => taken[2] = true,
            _ => untyped += 1,
        }
    }
    if untyped > taken.iter().filter(|used| !**used).count() {
        return Err("backend.errors.contactGraphAddressLimit".into());
    }
    Ok(())
}

fn address_value(address: &CardAddress) -> [String; 5] {
    let part = |value: &Option<String>| value.as_deref().unwrap_or("").trim().to_lowercase();
    [
        part(&address.street),
        part(&address.city),
        part(&address.region),
        part(&address.postal_code),
        part(&address.country),
    ]
}

/// For each address the user now has, which address of the server's stored
/// copy (`old`, in its own order) it stands for. An address is found by its
/// value; one whose value was edited stands for a base address that is gone.
/// Never by position, so a removed first address cannot hand its identity to
/// the next one.
pub fn pair_addresses(
    old: &[CardAddress],
    base: &[CardAddress],
    now: &[CardAddress],
) -> Vec<Option<usize>> {
    let mut used = vec![false; old.len()];
    let mut out: Vec<Option<usize>> = vec![None; now.len()];
    let find = |used: &mut [bool], wanted: &[String; 5]| {
        let index = old
            .iter()
            .enumerate()
            .position(|(index, item)| !used[index] && &address_value(item) == wanted)?;
        used[index] = true;
        Some(index)
    };
    for (slot, address) in out.iter_mut().zip(now) {
        *slot = find(&mut used, &address_value(address));
    }
    let kept: Vec<[String; 5]> = now.iter().map(address_value).collect();
    let mut gone = base
        .iter()
        .filter(|address| !kept.contains(&address_value(address)))
        .map(address_value)
        .collect::<Vec<_>>()
        .into_iter();
    for slot in out.iter_mut().filter(|slot| slot.is_none()) {
        let Some(wanted) = gone.next() else { break };
        *slot = find(&mut used, &wanted);
    }
    out
}

/// Whether a card read back from the server is what a create sent. Names the
/// server derives (a display name beside given and family name) and number
/// formats it normalizes are not differences.
pub fn payload_matches(sent: &CardFields, found: &CardFields) -> bool {
    let digits = |value: &str| -> String {
        value
            .chars()
            .filter(|ch| ch.is_ascii_digit() || *ch == '+')
            .collect()
    };
    let structured = sent.given_name.is_some() || sent.family_name.is_some();
    let emails = |fields: &CardFields| {
        let mut values: Vec<String> = fields
            .emails
            .iter()
            .map(|e| e.value.to_lowercase())
            .collect();
        values.sort();
        values
    };
    let phones = |fields: &CardFields| {
        let mut values: Vec<String> = fields.phones.iter().map(|p| digits(&p.value)).collect();
        values.sort();
        values
    };
    let addresses = |fields: &CardFields| {
        let mut values: Vec<[String; 5]> = fields.addresses.iter().map(address_value).collect();
        values.sort();
        values
    };
    // A server splits an unstructured name itself and may derive a display name.
    let names = if structured {
        sent.given_name == found.given_name && sent.family_name == found.family_name
    } else {
        sent.display_name.is_none() || sent.display_name == found.display_name
    };
    names
        && sent.organization == found.organization
        && sent.job_title == found.job_title
        && sent.birthday == found.birthday
        && sent.notes == found.notes
        && emails(sent) == emails(found)
        && phones(sent) == phones(found)
        && addresses(sent) == addresses(found)
        && sent.categories == found.categories
        && sent.groups == found.groups
}

pub fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The kinds stored and shown; everything else folds into `other`.
pub fn normalize_kind(kind: Option<&str>) -> Option<String> {
    let kind = kind?.trim().to_ascii_lowercase();
    let kind = match kind.as_str() {
        "" => return None,
        "home" => "home",
        "work" | "business" => "work",
        "cell" | "mobile" => "mobile",
        "fax" => "fax",
        _ => "other",
    };
    Some(kind.to_owned())
}

/// `YYYY-MM-DD` or `--MM-DD`; anything else is dropped rather than guessed.
pub fn normalize_birthday(value: &str) -> Option<String> {
    let value = value.trim();
    let date = value.split(['T', ' ']).next().unwrap_or(value);
    let digits: String = date.chars().filter(|ch| *ch != '-').collect();
    if !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let (year, month, day) = match (date.starts_with("--"), digits.len()) {
        (true, 4) => (None, &digits[0..2], &digits[2..4]),
        (false, 8) => (Some(&digits[0..4]), &digits[4..6], &digits[6..8]),
        _ => return None,
    };
    let month_number: u32 = month.parse().ok()?;
    let day_number: u32 = day.parse().ok()?;
    if !(1..=12).contains(&month_number) || !(1..=31).contains(&day_number) {
        return None;
    }
    // Google and Graph use year 1 / 1604 as "no year".
    match year {
        Some(year) if year == "0000" || year == "0001" || year == "1604" => {
            Some(format!("--{month}-{day}"))
        }
        Some(year) => Some(format!("{year}-{month}-{day}")),
        None => Some(format!("--{month}-{day}")),
    }
}

impl CardFields {
    /// Trim, drop empties and duplicates, and make exactly one e-mail primary.
    pub fn normalized(mut self) -> Self {
        self.display_name = clean(self.display_name);
        self.given_name = clean(self.given_name);
        self.family_name = clean(self.family_name);
        self.organization = clean(self.organization);
        self.job_title = clean(self.job_title);
        self.notes = clean(self.notes);
        self.birthday = self.birthday.as_deref().and_then(normalize_birthday);

        let mut seen = std::collections::HashSet::new();
        self.emails = self
            .emails
            .into_iter()
            .filter_map(|email| {
                let value = crate::db::contacts::normalize_email(&email.value)?;
                seen.insert(value.clone()).then(|| CardEmail {
                    value,
                    kind: normalize_kind(email.kind.as_deref()),
                    primary: email.primary,
                })
            })
            .collect();
        ensure_one_primary(self.emails.iter_mut().map(|email| &mut email.primary));

        self.phones = self
            .phones
            .into_iter()
            .filter_map(|phone| {
                let value = phone.value.trim().to_owned();
                (!value.is_empty()).then(|| CardPhone {
                    value,
                    kind: normalize_kind(phone.kind.as_deref()),
                })
            })
            .collect();

        self.addresses = self
            .addresses
            .into_iter()
            .map(|address| CardAddress {
                kind: normalize_kind(address.kind.as_deref()),
                street: clean(address.street),
                city: clean(address.city),
                region: clean(address.region),
                postal_code: clean(address.postal_code),
                country: clean(address.country),
            })
            .filter(|address| !address.is_empty())
            .collect();

        let mut categories = std::collections::HashSet::new();
        self.categories = self
            .categories
            .into_iter()
            .map(|category| category.trim().to_owned())
            .filter(|category| !category.is_empty() && categories.insert(category.to_lowercase()))
            .collect();
        self.groups.retain(|group| !group.trim().is_empty());
        self.groups.sort();
        self.groups.dedup();
        self
    }

    /// The name to show: the display name, else given and family name joined.
    pub fn label(&self) -> Option<String> {
        if let Some(name) = &self.display_name {
            return Some(name.clone());
        }
        let joined = [self.given_name.as_deref(), self.family_name.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        (!joined.is_empty()).then_some(joined)
    }

    pub fn primary_email(&self) -> Option<&str> {
        self.emails
            .iter()
            .find(|email| email.primary)
            .or_else(|| self.emails.first())
            .map(|email| email.value.as_str())
    }
}

fn ensure_one_primary<'a>(flags: impl Iterator<Item = &'a mut bool>) {
    let mut flags: Vec<&mut bool> = flags.collect();
    let first_primary = flags.iter().position(|flag| **flag);
    for (index, flag) in flags.iter_mut().enumerate() {
        **flag = Some(index) == first_primary.or(Some(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizing_keeps_one_primary_email_and_drops_duplicates() {
        let fields = CardFields {
            emails: vec![
                CardEmail {
                    value: " A@Example.test ".into(),
                    kind: Some("WORK".into()),
                    primary: true,
                },
                CardEmail {
                    value: "a@example.test".into(),
                    kind: None,
                    primary: false,
                },
                CardEmail {
                    value: "b@example.test".into(),
                    kind: Some("cell".into()),
                    primary: true,
                },
                CardEmail {
                    value: "not an address".into(),
                    kind: None,
                    primary: false,
                },
            ],
            ..Default::default()
        }
        .normalized();
        assert_eq!(fields.emails.len(), 2);
        assert_eq!(fields.emails[0].value, "a@example.test");
        assert_eq!(fields.emails[0].kind.as_deref(), Some("work"));
        assert!(fields.emails[0].primary && !fields.emails[1].primary);
    }

    #[test]
    fn a_card_without_a_primary_flag_gets_the_first_email() {
        let fields = CardFields {
            emails: vec![
                CardEmail {
                    value: "x@example.test".into(),
                    ..Default::default()
                },
                CardEmail {
                    value: "y@example.test".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
        .normalized();
        assert_eq!(fields.primary_email(), Some("x@example.test"));
        assert!(fields.emails[0].primary);
    }

    #[test]
    fn birthdays_accept_the_provider_spellings() {
        assert_eq!(
            normalize_birthday("1990-05-01").as_deref(),
            Some("1990-05-01")
        );
        assert_eq!(
            normalize_birthday("19900501").as_deref(),
            Some("1990-05-01")
        );
        assert_eq!(
            normalize_birthday("1990-05-01T00:00:00Z").as_deref(),
            Some("1990-05-01")
        );
        assert_eq!(normalize_birthday("--0501").as_deref(), Some("--05-01"));
        assert_eq!(normalize_birthday("0001-05-01").as_deref(), Some("--05-01"));
        assert_eq!(normalize_birthday("1990-13-01"), None);
        assert_eq!(normalize_birthday("soon"), None);
    }
}
