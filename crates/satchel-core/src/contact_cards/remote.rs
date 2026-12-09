//! Google People and Microsoft Graph contact requests: reading whole cards,
//! and writing them back with the server's etag as precondition.
//!
//! Base URLs are parameters so the request building and the conflict mapping
//! run against a fake server in tests.

use std::time::Duration;

use reqwest::{header, Method, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};

use crate::utils::http::{read_limited, LimitedReadError};

use super::{
    clean, normalize_birthday, normalize_kind, CardAddress, CardEmail, CardFields, CardPhone,
    Changes,
};

/// A success answer is read up to this; a listing page is the largest.
const MAX_SUCCESS_BODY: usize = 64 << 20;
/// An error answer is only classified, never shown.
const MAX_ERROR_BODY: usize = 64 << 10;
/// The most emails or phones a person listing carries; a person at the cap may have more.
const GOOGLE_LISTING_CAP: usize = 100;

pub const GOOGLE_PEOPLE_BASE: &str = "https://people.googleapis.com/v1";
pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";

/// What a read asks for. `metadata` carries the source etag an update needs,
/// `memberships` the contact groups, `clientData` the marker a create leaves for finding it again (`userDefined`
/// only for the one earlier versions left there).
const GOOGLE_READ_FIELDS: &str =
    "metadata,names,emailAddresses,phoneNumbers,organizations,birthdays,addresses,biographies,userDefined,clientData,memberships";
/// In `clientData`, which Google Contacts does not show.
const GOOGLE_MARKER_KEY: &str = "satchelId";
/// A custom field the contact's page showed; moved on the next write.
const GOOGLE_SHOWN_MARKER_KEY: &str = "Satchel ID";
/// Memberships every contact has; they are not groups anyone picked.
const GOOGLE_ALL_CONTACTS: [&str; 2] = ["contactGroups/myContacts", "contactGroups/all"];
/// A named property of our own, so a create can be found again by its key.
const GRAPH_MARKER_ID: &str = "String {00020329-0000-0000-C000-000000000046} Name SatchelCreateKey";
/// Expanded on every read so the create marker comes back with the contact.
const GRAPH_EXPAND: &str = "singleValueExtendedProperties($filter=id eq 'String {00020329-0000-0000-C000-000000000046} Name SatchelCreateKey')";
const GRAPH_SELECT: &str = "id,displayName,givenName,surname,companyName,jobTitle,birthday,emailAddresses,businessPhones,homePhones,mobilePhone,homeAddress,businessAddress,otherAddress,personalNotes,categories";

/// Outlook keeps three addresses per contact.
pub const GRAPH_MAX_EMAILS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// The etag no longer matches (HTTP 412, Google's `FAILED_PRECONDITION`).
    Conflict,
    NotFound,
    /// 401/403: the token lacks the write scope or the book is read-only.
    Forbidden,
    RateLimited(Option<Duration>),
    /// A request the server will not accept however often it is repeated.
    Permanent(String),
    Transient(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteCard {
    pub remote_id: String,
    pub etag: Option<String>,
    pub fields: CardFields,
    pub extra: Vec<String>,
    /// The server's own representation (JSON, or the vCard text), kept so a
    /// later edit patches it instead of rebuilding it from the model.
    pub raw: Option<String>,
    /// The identity a Satchel create left in the card (Google's and Graph's
    /// marker, a CardDAV UID); a pull uses it to recognise our own create.
    pub create_key: Option<String>,
}

/// What a write answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub remote_id: String,
    pub etag: Option<String>,
    pub raw: Option<String>,
}

fn transport(error: reqwest::Error) -> RemoteError {
    RemoteError::Transient(format!("contact request failed: {}", error.without_url()))
}

/// Map a failure status. The body is never copied into the error: it is
/// logged and can echo names or addresses. Google's etag mismatch is a 400.
async fn classify(response: Response) -> RemoteError {
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .map(Duration::from_secs);
    let body = match read_limited(response, MAX_ERROR_BODY).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    };
    match status {
        StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => RemoteError::Conflict,
        // Google answers a stale source etag with 400 and `failedPrecondition`.
        StatusCode::BAD_REQUEST
            if body.contains("FAILED_PRECONDITION") || body.contains("failedPrecondition") =>
        {
            RemoteError::Conflict
        }
        StatusCode::NOT_FOUND | StatusCode::GONE => RemoteError::NotFound,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => RemoteError::Forbidden,
        StatusCode::TOO_MANY_REQUESTS => RemoteError::RateLimited(retry_after),
        status if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
            RemoteError::Transient(format!("contact request failed with status {status}"))
        }
        status => RemoteError::Permanent(format!("contact request failed with status {status}")),
    }
}

async fn send(request: RequestBuilder) -> Result<Value, RemoteError> {
    let response = request.send().await.map_err(transport)?;
    if !response.status().is_success() {
        return Err(classify(response).await);
    }
    let bytes = read_limited(response, MAX_SUCCESS_BODY)
        .await
        .map_err(|error| match error {
            LimitedReadError::TooLarge => {
                RemoteError::Permanent("backend.errors.contactTooLarge".into())
            }
            LimitedReadError::Transport(error) => {
                RemoteError::Transient(format!("contact request failed: {error}"))
            }
        })?;
    let text = String::from_utf8_lossy(&bytes);
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text)
        .map_err(|_| RemoteError::Permanent("contact response was not JSON".into()))
}

fn text(value: &Value, key: &str) -> Option<String> {
    clean(value.get(key).and_then(Value::as_str).map(str::to_owned))
}

// ---------------------------------------------------------------- Google --

fn google_kind(kind: Option<&str>) -> Option<String> {
    let kind = kind?.to_ascii_lowercase();
    let mapped = match kind.as_str() {
        "mobile" | "workmobile" | "cell" => "mobile",
        "home" | "homefax" => "home",
        "work" => "work",
        "workfax" | "otherfax" => "fax",
        _ => "other",
    };
    normalize_kind(Some(mapped))
}

fn google_primary(item: &Value) -> bool {
    item["metadata"]["primary"].as_bool().unwrap_or(false)
}

fn primary_first(items: &[Value]) -> Option<&Value> {
    items
        .iter()
        .find(|item| google_primary(item))
        .or_else(|| items.first())
}

/// The contact source of a person: the part of `metadata.sources` an update
/// must quote, with its etag.
fn google_source(person: &Value) -> Option<&Value> {
    person["metadata"]["sources"]
        .as_array()?
        .iter()
        .find(|source| source["type"] == "CONTACT")
}

fn google_etag(person: &Value) -> Option<String> {
    google_source(person)
        .and_then(|source| text(source, "etag"))
        .or_else(|| text(person, "etag"))
}

fn keyed_value(person: &Value, list: &str, key: &str) -> Option<String> {
    person[list]
        .as_array()?
        .iter()
        .find(|item| item["key"] == key)
        .and_then(|item| text(item, "value"))
}

fn google_shown_marker(person: &Value) -> Option<String> {
    keyed_value(person, "userDefined", GOOGLE_SHOWN_MARKER_KEY)
}

fn google_marker(person: &Value) -> Option<String> {
    keyed_value(person, "clientData", GOOGLE_MARKER_KEY).or_else(|| google_shown_marker(person))
}

/// A group of the account's address book.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteGroup {
    pub resource_name: String,
    pub name: String,
    pub system: bool,
    pub etag: Option<String>,
}

fn google_group(group: &Value) -> Option<RemoteGroup> {
    let resource_name = text(group, "resourceName")?;
    Some(RemoteGroup {
        name: text(group, "formattedName").or_else(|| text(group, "name"))?,
        system: group["groupType"] == "SYSTEM_CONTACT_GROUP",
        etag: text(group, "etag"),
        resource_name,
    })
}

fn google_memberships(person: &Value) -> Vec<String> {
    person["memberships"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| text(&item["contactGroupMembership"], "contactGroupResourceName"))
        .collect()
}

/// The groups of a person as a card holds them.
fn google_groups(person: &Value) -> Vec<String> {
    let mut groups = google_memberships(person);
    groups.retain(|group| !GOOGLE_ALL_CONTACTS.contains(&group.as_str()));
    groups.sort();
    groups.dedup();
    groups
}

fn google_membership_items(groups: &[String]) -> Value {
    groups
        .iter()
        .map(|group| json!({ "contactGroupMembership": { "contactGroupResourceName": group } }))
        .collect()
}

pub fn google_person_to_card(person: &Value) -> Option<RemoteCard> {
    let remote_id = text(person, "resourceName")?;
    let list = |key: &str| person[key].as_array().cloned().unwrap_or_default();
    let names = list("names");
    let name = primary_first(&names);
    let organization = list("organizations").first().cloned();
    let birthday = list("birthdays")
        .iter()
        .find_map(|birthday| {
            let date = &birthday["date"];
            let month = date["month"].as_u64()?;
            let day = date["day"].as_u64()?;
            Some(match date["year"].as_u64() {
                Some(year) => format!("{year:04}-{month:02}-{day:02}"),
                None => format!("--{month:02}-{day:02}"),
            })
        })
        .and_then(|value| normalize_birthday(&value));
    let fields = CardFields {
        display_name: name.and_then(|name| text(name, "displayName")),
        given_name: name.and_then(|name| text(name, "givenName")),
        family_name: name.and_then(|name| text(name, "familyName")),
        organization: organization.as_ref().and_then(|org| text(org, "name")),
        job_title: organization.as_ref().and_then(|org| text(org, "title")),
        birthday,
        notes: list("biographies")
            .first()
            .and_then(|bio| text(bio, "value")),
        emails: list("emailAddresses")
            .iter()
            .filter_map(|email| {
                Some(CardEmail {
                    value: text(email, "value")?,
                    kind: google_kind(email["type"].as_str()),
                    primary: google_primary(email),
                })
            })
            .collect(),
        phones: list("phoneNumbers")
            .iter()
            .filter_map(|phone| {
                Some(CardPhone {
                    value: text(phone, "value")?,
                    kind: google_kind(phone["type"].as_str()),
                })
            })
            .collect(),
        addresses: list("addresses")
            .iter()
            .map(|address| CardAddress {
                kind: google_kind(address["type"].as_str()),
                street: text(address, "streetAddress"),
                city: text(address, "city"),
                region: text(address, "region"),
                postal_code: text(address, "postalCode"),
                country: text(address, "country"),
            })
            .collect(),
        categories: Vec::new(),
        groups: google_groups(person),
    }
    .normalized();
    Some(RemoteCard {
        remote_id,
        etag: google_etag(person),
        fields,
        extra: Vec::new(),
        raw: Some(person.to_string()),
        create_key: google_marker(person),
    })
}

fn google_type(kind: Option<&str>) -> Value {
    match kind {
        Some("mobile") => json!("mobile"),
        Some("fax") => json!("workFax"),
        Some(kind @ ("home" | "work" | "other")) => json!(kind),
        _ => Value::Null,
    }
}

fn with_type(mut item: Value, kind: Option<&str>) -> Value {
    let kind = google_type(kind);
    if kind.is_null() {
        if let Some(map) = item.as_object_mut() {
            map.remove("type");
        }
    } else {
        item["type"] = kind;
    }
    item
}

/// Request-side copy of an item the server sent: its output-only parts removed.
fn writable(item: &Value) -> Value {
    let mut item = item.clone();
    if let Some(map) = item.as_object_mut() {
        for key in [
            "metadata",
            "formattedType",
            "formattedValue",
            "canonicalForm",
        ] {
            map.remove(key);
        }
    }
    item
}

/// The item for a list entry whose kind the user may have changed: an item
/// the server sent keeps its own type (a custom label, a work fax) unless the
/// user picked another kind; a new one gets the kind's type.
fn typed(found: Option<&Value>, fresh: Value, kind: Option<&str>) -> Value {
    match found {
        Some(item) if google_kind(item["type"].as_str()) == normalize_kind(kind) => writable(item),
        Some(item) => with_type(writable(item), kind),
        None => with_type(fresh, kind),
    }
}

fn google_item_address(item: &Value) -> CardAddress {
    CardAddress {
        kind: google_kind(item["type"].as_str()),
        street: text(item, "streetAddress"),
        city: text(item, "city"),
        region: text(item, "region"),
        postal_code: text(item, "postalCode"),
        country: text(item, "country"),
    }
}

fn set_or_remove(item: &mut Value, key: &str, value: Option<&str>) {
    match value {
        Some(value) => item[key] = json!(value),
        None => {
            if let Some(map) = item.as_object_mut() {
                map.remove(key);
            }
        }
    }
}

fn google_date(birthday: &str) -> Option<Value> {
    let (year, rest) = match birthday.strip_prefix("--") {
        Some(rest) => (None, rest.to_owned()),
        None => (
            birthday.get(0..4).and_then(|year| year.parse::<u32>().ok()),
            birthday.get(5..)?.to_owned(),
        ),
    };
    let (month, day) = rest.split_once('-')?;
    let mut date = json!({ "month": month.parse::<u32>().ok()?, "day": day.parse::<u32>().ok()? });
    if let Some(year) = year {
        date["year"] = json!(year);
    }
    Some(date)
}

/// A whole card for a create.
pub fn google_create_body(fields: &CardFields, create_key: &str) -> Value {
    let mut body = serde_json::Map::new();
    if fields.given_name.is_some() || fields.family_name.is_some() {
        body.insert(
            "names".into(),
            json!([{ "givenName": fields.given_name, "familyName": fields.family_name }]),
        );
    } else if let Some(name) = &fields.display_name {
        body.insert("names".into(), json!([{ "unstructuredName": name }]));
    }
    if !fields.emails.is_empty() {
        body.insert(
            "emailAddresses".into(),
            Value::Array(
                fields
                    .emails
                    .iter()
                    .map(|email| with_type(json!({ "value": email.value }), email.kind.as_deref()))
                    .collect(),
            ),
        );
    }
    if !fields.phones.is_empty() {
        body.insert(
            "phoneNumbers".into(),
            Value::Array(
                fields
                    .phones
                    .iter()
                    .map(|phone| with_type(json!({ "value": phone.value }), phone.kind.as_deref()))
                    .collect(),
            ),
        );
    }
    if fields.organization.is_some() || fields.job_title.is_some() {
        body.insert(
            "organizations".into(),
            json!([{ "name": fields.organization, "title": fields.job_title }]),
        );
    }
    if let Some(date) = fields.birthday.as_deref().and_then(google_date) {
        body.insert("birthdays".into(), json!([{ "date": date }]));
    }
    if !fields.addresses.is_empty() {
        body.insert(
            "addresses".into(),
            Value::Array(
                fields
                    .addresses
                    .iter()
                    .map(|address| {
                        with_type(
                            json!({
                                "streetAddress": address.street,
                                "city": address.city,
                                "region": address.region,
                                "postalCode": address.postal_code,
                                "country": address.country,
                            }),
                            address.kind.as_deref(),
                        )
                    })
                    .collect(),
            ),
        );
    }
    if let Some(notes) = &fields.notes {
        body.insert(
            "biographies".into(),
            json!([{ "value": notes, "contentType": "TEXT_PLAIN" }]),
        );
    }
    if !fields.groups.is_empty() {
        let mut groups = vec![GOOGLE_ALL_CONTACTS[0].to_owned()];
        groups.extend(fields.groups.iter().cloned());
        body.insert("memberships".into(), google_membership_items(&groups));
    }
    body.insert(
        "clientData".into(),
        json!([{ "key": GOOGLE_MARKER_KEY, "value": create_key }]),
    );
    Value::Object(body)
}

/// The patch for an edit: the contact source with its etag, and only the
/// groups that changed, each built from the server's own items so what the
/// model does not carry (middle names, units, PO boxes) survives. `None`
/// when nothing the server stores has changed.
pub fn google_update_body(
    raw: &Value,
    base: &CardFields,
    fields: &CardFields,
) -> Option<(Value, Vec<&'static str>)> {
    let changes = Changes::between(base, fields);
    let existing = |key: &str| raw[key].as_array().cloned().unwrap_or_default();
    let mut body = serde_json::Map::new();
    let mut mask = Vec::new();
    if changes.names {
        let names = existing("names");
        let mut name = primary_first(&names)
            .map(writable)
            .unwrap_or_else(|| json!({}));
        // Google composes the display name from the parts, so a rename of the
        // display name alone is sent as the whole name, for Google to split.
        let parts = fields.given_name.is_some() || fields.family_name.is_some();
        let renamed_whole =
            base.given_name == fields.given_name && base.family_name == fields.family_name;
        let names = match &fields.display_name {
            Some(display) if renamed_whole || !parts => {
                if let Some(map) = name.as_object_mut() {
                    for key in [
                        "givenName",
                        "middleName",
                        "familyName",
                        "honorificPrefix",
                        "honorificSuffix",
                        "displayName",
                    ] {
                        map.remove(key);
                    }
                }
                name["unstructuredName"] = json!(display);
                json!([name])
            }
            _ if parts => {
                set_or_remove(&mut name, "givenName", fields.given_name.as_deref());
                set_or_remove(&mut name, "familyName", fields.family_name.as_deref());
                if let Some(map) = name.as_object_mut() {
                    map.remove("displayName");
                    map.remove("unstructuredName");
                }
                json!([name])
            }
            _ => json!([]),
        };
        body.insert("names".into(), names);
        mask.push("names");
    }
    if changes.emails {
        let old = existing("emailAddresses");
        let items: Vec<Value> = fields
            .emails
            .iter()
            .map(|email| {
                let found = old.iter().find(|item| {
                    text(item, "value")
                        .is_some_and(|value| value.eq_ignore_ascii_case(&email.value))
                });
                typed(
                    found,
                    json!({ "value": email.value }),
                    email.kind.as_deref(),
                )
            })
            .collect();
        let mut items = items;
        // Addresses the listing never showed (past its cap) are not the user's to remove.
        items.extend(
            old.iter()
                .filter(|item| {
                    text(item, "value").is_some_and(|value| {
                        !base
                            .emails
                            .iter()
                            .any(|email| email.value.eq_ignore_ascii_case(&value))
                    })
                })
                .map(writable),
        );
        body.insert("emailAddresses".into(), Value::Array(items));
        mask.push("emailAddresses");
    }
    if changes.phones {
        let old = existing("phoneNumbers");
        let items: Vec<Value> = fields
            .phones
            .iter()
            .map(|phone| {
                let found = old
                    .iter()
                    .find(|item| text(item, "value").as_deref() == Some(&phone.value));
                typed(
                    found,
                    json!({ "value": phone.value }),
                    phone.kind.as_deref(),
                )
            })
            .collect();
        let mut items = items;
        items.extend(
            old.iter()
                .filter(|item| {
                    text(item, "value")
                        .is_some_and(|value| !base.phones.iter().any(|phone| phone.value == value))
                })
                .map(writable),
        );
        body.insert("phoneNumbers".into(), Value::Array(items));
        mask.push("phoneNumbers");
    }
    if changes.organization {
        let mut items = existing("organizations");
        if fields.organization.is_none() && fields.job_title.is_none() {
            if !items.is_empty() {
                items.remove(0);
            }
        } else {
            let mut first = items.first().map(writable).unwrap_or_else(|| json!({}));
            set_or_remove(&mut first, "name", fields.organization.as_deref());
            set_or_remove(&mut first, "title", fields.job_title.as_deref());
            if items.is_empty() {
                items.push(first);
            } else {
                items[0] = first;
            }
        }
        body.insert(
            "organizations".into(),
            Value::Array(items.iter().map(writable).collect()),
        );
        mask.push("organizations");
    }
    if changes.birthday {
        let mut items = existing("birthdays");
        match fields.birthday.as_deref().and_then(google_date) {
            Some(date) => {
                let mut first = items.first().map(writable).unwrap_or_else(|| json!({}));
                first["date"] = date;
                if let Some(map) = first.as_object_mut() {
                    map.remove("text");
                }
                if items.is_empty() {
                    items.push(first);
                } else {
                    items[0] = first;
                }
            }
            None => {
                if !items.is_empty() {
                    items.remove(0);
                }
            }
        }
        body.insert(
            "birthdays".into(),
            Value::Array(items.iter().map(writable).collect()),
        );
        mask.push("birthdays");
    }
    if changes.addresses {
        let old = existing("addresses");
        let stored: Vec<CardAddress> = old.iter().map(google_item_address).collect();
        let pairs = super::pair_addresses(&stored, &base.addresses, &fields.addresses);
        let items: Vec<Value> = fields
            .addresses
            .iter()
            .zip(pairs)
            .map(|(address, pair)| {
                let found = pair.and_then(|index| old.get(index));
                let mut item = typed(found, json!({}), address.kind.as_deref());
                set_or_remove(&mut item, "streetAddress", address.street.as_deref());
                set_or_remove(&mut item, "city", address.city.as_deref());
                set_or_remove(&mut item, "region", address.region.as_deref());
                set_or_remove(&mut item, "postalCode", address.postal_code.as_deref());
                set_or_remove(&mut item, "country", address.country.as_deref());
                if let Some(map) = item.as_object_mut() {
                    map.remove("formattedValue");
                }
                item
            })
            .collect();
        let mut items = items;
        // An address with nothing the editor shows (a PO box only) is not the user's to drop.
        items.extend(
            old.iter()
                .zip(&stored)
                .filter(|(_, address)| address.is_empty())
                .map(|(item, _)| writable(item)),
        );
        body.insert("addresses".into(), Value::Array(items));
        mask.push("addresses");
    }
    if changes.notes {
        let mut items = existing("biographies");
        match &fields.notes {
            Some(notes) => {
                let mut first = items.first().map(writable).unwrap_or_else(|| json!({}));
                first["value"] = json!(notes);
                first["contentType"] = json!("TEXT_PLAIN");
                if items.is_empty() {
                    items.push(first);
                } else {
                    items[0] = first;
                }
            }
            None => {
                if !items.is_empty() {
                    items.remove(0);
                }
            }
        }
        body.insert(
            "biographies".into(),
            Value::Array(items.iter().map(writable).collect()),
        );
        mask.push("biographies");
    }
    if changes.groups {
        let mut groups = google_memberships(raw);
        groups.retain(|group| GOOGLE_ALL_CONTACTS.contains(&group.as_str()));
        groups.extend(fields.groups.iter().cloned());
        // Google refuses a contact that is in no group at all.
        if groups.is_empty() {
            groups.push(GOOGLE_ALL_CONTACTS[0].to_owned());
        }
        body.insert("memberships".into(), google_membership_items(&groups));
        mask.push("memberships");
    }
    if mask.is_empty() {
        return None;
    }
    // Moves the shown field into hidden data; a hidden value already there wins.
    if let (Some(_), Some(marker)) = (google_shown_marker(raw), google_marker(raw)) {
        let others = |list: &str, key: &str| -> Vec<Value> {
            existing(list)
                .iter()
                .filter(|item| item["key"] != key)
                .map(writable)
                .collect()
        };
        let mut data = others("clientData", GOOGLE_MARKER_KEY);
        data.push(json!({ "key": GOOGLE_MARKER_KEY, "value": marker }));
        body.insert("clientData".into(), Value::Array(data));
        body.insert(
            "userDefined".into(),
            Value::Array(others("userDefined", GOOGLE_SHOWN_MARKER_KEY)),
        );
        mask.extend(["clientData", "userDefined"]);
    }
    // Google compares this with the contact's current source etag.
    let source = google_source(raw)?;
    body.insert(
        "metadata".into(),
        json!({ "sources": [{
            "type": "CONTACT",
            "id": source["id"],
            "etag": source["etag"],
        }] }),
    );
    Some((Value::Object(body), mask))
}

pub struct GoogleClient<'a> {
    pub client: &'a reqwest::Client,
    pub token: &'a str,
    pub base: &'a str,
}

impl GoogleClient<'_> {
    fn request(&self, method: Method, url: String) -> RequestBuilder {
        self.client.request(method, url).bearer_auth(self.token)
    }

    pub async fn list(&self) -> Result<Vec<RemoteCard>, RemoteError> {
        let mut cards = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut request = self
                .request(Method::GET, format!("{}/people/me/connections", self.base))
                .query(&[("personFields", GOOGLE_READ_FIELDS), ("pageSize", "1000")]);
            if let Some(token) = &page_token {
                request = request.query(&[("pageToken", token.as_str())]);
            }
            let page = send(request).await?;
            cards.extend(
                page["connections"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(google_person_to_card),
            );
            page_token = text(&page, "nextPageToken");
            if page_token.is_none() {
                return Ok(cards);
            }
        }
    }

    pub async fn get(&self, remote_id: &str) -> Result<RemoteCard, RemoteError> {
        let person = send(
            self.request(Method::GET, format!("{}/{remote_id}", self.base))
                .query(&[("personFields", GOOGLE_READ_FIELDS)]),
        )
        .await?;
        google_person_to_card(&person)
            .ok_or_else(|| RemoteError::Permanent("contact response had no resource name".into()))
    }

    /// The contact an earlier, unanswered create left behind.
    pub async fn find_created(&self, create_key: &str) -> Result<Option<RemoteCard>, RemoteError> {
        Ok(self.list().await?.into_iter().find(|card| {
            card.raw
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|person| google_marker(&person))
                .as_deref()
                == Some(create_key)
        }))
    }

    pub async fn create(
        &self,
        fields: &CardFields,
        create_key: &str,
    ) -> Result<Written, RemoteError> {
        let person = send(
            self.request(Method::POST, format!("{}/people:createContact", self.base))
                .query(&[("personFields", GOOGLE_READ_FIELDS)])
                .json(&google_create_body(fields, create_key)),
        )
        .await?;
        Ok(Written {
            remote_id: text(&person, "resourceName").ok_or_else(|| {
                RemoteError::Permanent("contact response had no resource name".into())
            })?,
            etag: google_etag(&person),
            raw: Some(person.to_string()),
        })
    }

    /// Patch the changed groups. With nothing to send the stored state stands.
    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        raw: &str,
        base: &CardFields,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let mut person: Value = serde_json::from_str(raw)
            .map_err(|_| RemoteError::Permanent("stored contact was unreadable".into()))?;
        // A listing stops at 100 emails or phones: a person at that count may
        // have more, so read the whole person before rewriting such a list. A
        // copy with the shown marker was read without `clientData`, and an
        // older one without the memberships a change of groups starts from.
        let regrouped = base.groups != fields.groups;
        let unread_groups = regrouped && person["memberships"].is_null();
        let at_cap = ["emailAddresses", "phoneNumbers"].iter().any(|key| {
            person[*key]
                .as_array()
                .is_some_and(|l| l.len() >= GOOGLE_LISTING_CAP)
        });
        if at_cap || unread_groups || google_shown_marker(&person).is_some() {
            let full = self.get(remote_id).await?;
            let full: Value = full
                .raw
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .ok_or_else(|| RemoteError::Permanent("contact response was unreadable".into()))?;
            // The edit was made on the stored etag; a person that moved on is a conflict.
            if google_etag(&full) != google_etag(&person) {
                return Err(RemoteError::Conflict);
            }
            person = full;
        }
        // Groups are replaced as a whole: only on top of the ones the edit saw.
        if regrouped && google_groups(&person) != base.groups {
            return Err(RemoteError::Conflict);
        }
        let Some((body, mask)) = google_update_body(&person, base, fields) else {
            return Ok(Written {
                remote_id: remote_id.to_owned(),
                etag: etag.map(str::to_owned),
                raw: Some(raw.to_owned()),
            });
        };
        let updated = send(
            self.request(
                Method::PATCH,
                format!("{}/{remote_id}:updateContact", self.base),
            )
            .query(&[
                ("updatePersonFields", mask.join(",").as_str()),
                ("personFields", GOOGLE_READ_FIELDS),
            ])
            .json(&body),
        )
        .await?;
        Ok(Written {
            remote_id: remote_id.to_owned(),
            etag: google_etag(&updated),
            raw: Some(updated.to_string()),
        })
    }

    pub async fn list_groups(&self) -> Result<Vec<RemoteGroup>, RemoteError> {
        let mut groups = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut request = self
                .request(Method::GET, format!("{}/contactGroups", self.base))
                .query(&[("groupFields", "name,groupType"), ("pageSize", "1000")]);
            if let Some(token) = &page_token {
                request = request.query(&[("pageToken", token.as_str())]);
            }
            let page = send(request).await?;
            groups.extend(
                page["contactGroups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(google_group)
                    .filter(|group| !GOOGLE_ALL_CONTACTS.contains(&group.resource_name.as_str())),
            );
            page_token = text(&page, "nextPageToken");
            if page_token.is_none() {
                return Ok(groups);
            }
        }
    }

    async fn write_group(&self, request: RequestBuilder) -> Result<RemoteGroup, RemoteError> {
        google_group(&send(request).await?)
            .ok_or_else(|| RemoteError::Permanent("contact group response was incomplete".into()))
    }

    pub async fn create_group(&self, name: &str) -> Result<RemoteGroup, RemoteError> {
        let request = self
            .request(Method::POST, format!("{}/contactGroups", self.base))
            .json(&json!({
                "contactGroup": { "name": name },
                "readGroupFields": "name,groupType",
            }));
        self.write_group(request).await
    }

    pub async fn rename_group(
        &self,
        resource_name: &str,
        name: &str,
        etag: Option<&str>,
    ) -> Result<RemoteGroup, RemoteError> {
        let request = self
            .request(Method::PUT, format!("{}/{resource_name}", self.base))
            .json(&json!({
                "contactGroup": { "resourceName": resource_name, "name": name, "etag": etag },
                "updateGroupFields": "name",
                "readGroupFields": "name,groupType",
            }));
        self.write_group(request).await
    }

    pub async fn delete_group(&self, resource_name: &str) -> Result<(), RemoteError> {
        send(
            self.request(Method::DELETE, format!("{}/{resource_name}", self.base))
                .query(&[("deleteContacts", "false")]),
        )
        .await
        .map(|_| ())
    }

    pub async fn delete(&self, remote_id: &str) -> Result<(), RemoteError> {
        send(self.request(
            Method::DELETE,
            format!("{}/{remote_id}:deleteContact", self.base),
        ))
        .await
        .map(|_| ())
    }
}

// ----------------------------------------------------------------- Graph --

fn graph_address(value: &Value, kind: &str) -> Option<CardAddress> {
    let address = CardAddress {
        kind: Some(kind.to_owned()),
        street: text(value, "street"),
        city: text(value, "city"),
        region: text(value, "state"),
        postal_code: text(value, "postalCode"),
        country: text(value, "countryOrRegion"),
    };
    (!address.is_empty()).then_some(address)
}

fn graph_marker(contact: &Value) -> Option<String> {
    contact["singleValueExtendedProperties"]
        .as_array()?
        .iter()
        .find(|item| {
            item["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(GRAPH_MARKER_ID))
        })
        .and_then(|item| text(item, "value"))
}

pub fn graph_contact_to_card(contact: &Value) -> Option<RemoteCard> {
    let remote_id = text(contact, "id")?;
    let strings = |key: &str| -> Vec<String> {
        contact[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| clean(value.as_str().map(str::to_owned)))
            .collect()
    };
    let mut phones: Vec<CardPhone> = strings("businessPhones")
        .into_iter()
        .map(|value| CardPhone {
            value,
            kind: Some("work".into()),
        })
        .collect();
    phones.extend(strings("homePhones").into_iter().map(|value| CardPhone {
        value,
        kind: Some("home".into()),
    }));
    if let Some(value) = text(contact, "mobilePhone") {
        phones.push(CardPhone {
            value,
            kind: Some("mobile".into()),
        });
    }
    let fields = CardFields {
        display_name: text(contact, "displayName"),
        given_name: text(contact, "givenName"),
        family_name: text(contact, "surname"),
        organization: text(contact, "companyName"),
        job_title: text(contact, "jobTitle"),
        birthday: text(contact, "birthday").and_then(|value| normalize_birthday(&value)),
        notes: text(contact, "personalNotes"),
        emails: contact["emailAddresses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|email| {
                Some(CardEmail {
                    value: text(email, "address")?,
                    kind: None,
                    primary: false,
                })
            })
            .collect(),
        phones,
        addresses: [
            ("homeAddress", "home"),
            ("businessAddress", "work"),
            ("otherAddress", "other"),
        ]
        .iter()
        .filter_map(|(key, kind)| graph_address(&contact[*key], kind))
        .collect(),
        categories: strings("categories"),
        groups: Vec::new(),
    }
    .normalized();
    Some(RemoteCard {
        remote_id,
        etag: text(contact, "@odata.etag"),
        fields,
        extra: Vec::new(),
        raw: Some(contact.to_string()),
        create_key: graph_marker(contact),
    })
}

fn graph_address_body(address: Option<&CardAddress>) -> Value {
    match address {
        Some(address) => json!({
            "street": address.street,
            "city": address.city,
            "state": address.region,
            "postalCode": address.postal_code,
            "countryOrRegion": address.country,
        }),
        None => Value::Null,
    }
}

/// Graph has typed buckets, not typed lists: one mobile number, home and
/// business lists, one address each for home, business and other.
fn graph_phone_buckets(fields: &CardFields) -> (Option<String>, Vec<String>, Vec<String>) {
    let mut mobile = None;
    let (mut home, mut business) = (Vec::new(), Vec::new());
    for phone in &fields.phones {
        match phone.kind.as_deref() {
            Some("mobile") if mobile.is_none() => mobile = Some(phone.value.clone()),
            Some("mobile" | "home") => home.push(phone.value.clone()),
            _ => business.push(phone.value.clone()),
        }
    }
    (mobile, home, business)
}

/// The first address of a kind takes its slot; the rest fill what is free.
fn graph_slots(fields: &CardFields) -> [Option<&CardAddress>; 3] {
    let mut slots: [Option<&CardAddress>; 3] = [None, None, None];
    let mut rest = Vec::new();
    for address in &fields.addresses {
        let index = match address.kind.as_deref() {
            Some("home") => Some(0),
            Some("work") => Some(1),
            Some("other") => Some(2),
            _ => None,
        };
        match index {
            Some(index) if slots[index].is_none() => slots[index] = Some(address),
            _ => rest.push(address),
        }
    }
    for address in rest {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(address);
        }
    }
    slots
}

const GRAPH_SLOT_KEYS: [&str; 3] = ["homeAddress", "businessAddress", "otherAddress"];

fn graph_birthday(birthday: &str) -> String {
    match birthday.strip_prefix("--") {
        Some(rest) => format!("0001-{rest}T00:00:00Z"),
        None => format!("{birthday}T00:00:00Z"),
    }
}

/// A whole contact for a create, with the marker a lost answer can be found by.
pub fn graph_create_body(fields: &CardFields, create_key: &str) -> Result<Value, RemoteError> {
    super::validate_for_provider(super::CardProvider::Graph, fields)
        .map_err(RemoteError::Permanent)?;
    let (mobile, home, business) = graph_phone_buckets(fields);
    let slots = graph_slots(fields);
    Ok(json!({
        "displayName": fields.display_name,
        "givenName": fields.given_name,
        "surname": fields.family_name,
        "companyName": fields.organization,
        "jobTitle": fields.job_title,
        "birthday": fields.birthday.as_deref().map(graph_birthday),
        "personalNotes": fields.notes.clone().unwrap_or_default(),
        "categories": fields.categories,
        "emailAddresses": fields.emails.iter().map(|email| json!({"address": email.value, "name": email.value})).collect::<Vec<_>>(),
        "businessPhones": business,
        "homePhones": home,
        "mobilePhone": mobile,
        "homeAddress": graph_address_body(slots[0]),
        "businessAddress": graph_address_body(slots[1]),
        "otherAddress": graph_address_body(slots[2]),
        "singleValueExtendedProperties": [{ "id": GRAPH_MARKER_ID, "value": create_key }],
    }))
}

/// The properties that changed, nothing else: a notes edit sends `personalNotes` alone.
pub fn graph_update_body(
    raw: &Value,
    base: &CardFields,
    fields: &CardFields,
) -> Result<Option<Value>, RemoteError> {
    super::validate_for_provider(super::CardProvider::Graph, fields)
        .map_err(RemoteError::Permanent)?;
    let mut body = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        body.insert(key.to_owned(), value);
    };
    if base.display_name != fields.display_name {
        put("displayName", json!(fields.display_name));
    }
    if base.given_name != fields.given_name {
        put("givenName", json!(fields.given_name));
    }
    if base.family_name != fields.family_name {
        put("surname", json!(fields.family_name));
    }
    if base.organization != fields.organization {
        put("companyName", json!(fields.organization));
    }
    if base.job_title != fields.job_title {
        put("jobTitle", json!(fields.job_title));
    }
    if base.birthday != fields.birthday {
        put(
            "birthday",
            json!(fields.birthday.as_deref().map(graph_birthday)),
        );
    }
    if base.notes != fields.notes {
        put(
            "personalNotes",
            json!(fields.notes.clone().unwrap_or_default()),
        );
    }
    if base.categories != fields.categories {
        put("categories", json!(fields.categories));
    }
    if base.emails != fields.emails {
        let old = raw["emailAddresses"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let items: Vec<Value> = fields
            .emails
            .iter()
            .map(|email| {
                // An address that was already there keeps the name it has.
                let name = old
                    .iter()
                    .find(|item| {
                        text(item, "address").is_some_and(|a| a.eq_ignore_ascii_case(&email.value))
                    })
                    .and_then(|item| text(item, "name"))
                    .unwrap_or_else(|| email.value.clone());
                json!({ "address": email.value, "name": name })
            })
            .collect();
        put("emailAddresses", Value::Array(items));
    }
    if base.phones != fields.phones {
        let (mobile, home, business) = graph_phone_buckets(fields);
        put("businessPhones", json!(business));
        put("homePhones", json!(home));
        put("mobilePhone", json!(mobile));
    }
    if base.addresses != fields.addresses {
        let before = graph_slots(base);
        let after = graph_slots(fields);
        for (index, key) in GRAPH_SLOT_KEYS.iter().enumerate() {
            if before[index] != after[index] {
                put(key, graph_address_body(after[index]));
            }
        }
    }
    Ok((!body.is_empty()).then_some(Value::Object(body)))
}

pub struct GraphClient<'a> {
    pub client: &'a reqwest::Client,
    pub token: &'a str,
    pub base: &'a str,
}

impl GraphClient<'_> {
    fn request(&self, method: Method, url: String) -> RequestBuilder {
        self.client.request(method, url).bearer_auth(self.token)
    }

    pub async fn list(&self) -> Result<Vec<RemoteCard>, RemoteError> {
        let mut cards = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let request = match next.take() {
                Some(url) => self.request(Method::GET, url),
                None => self
                    .request(Method::GET, format!("{}/me/contacts", self.base))
                    .query(&[
                        ("$select", GRAPH_SELECT),
                        ("$top", "100"),
                        ("$expand", GRAPH_EXPAND),
                    ]),
            };
            let page = send(request).await?;
            cards.extend(
                page["value"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(graph_contact_to_card),
            );
            // Only follow links to the same Graph host: the token goes along.
            next = text(&page, "@odata.nextLink")
                .filter(|link| link.starts_with(self.base) || link.starts_with(GRAPH_BASE));
            if next.is_none() {
                return Ok(cards);
            }
        }
    }

    pub async fn get(&self, remote_id: &str) -> Result<RemoteCard, RemoteError> {
        let contact = send(
            self.request(
                Method::GET,
                format!("{}/me/contacts/{remote_id}", self.base),
            )
            .query(&[("$select", GRAPH_SELECT), ("$expand", GRAPH_EXPAND)]),
        )
        .await?;
        graph_contact_to_card(&contact)
            .ok_or_else(|| RemoteError::Permanent("contact response had no id".into()))
    }

    /// The contact an earlier, unanswered create left behind.
    pub async fn find_created(&self, create_key: &str) -> Result<Option<RemoteCard>, RemoteError> {
        let filter = format!(
            "singleValueExtendedProperties/any(ep: ep/id eq '{GRAPH_MARKER_ID}' and ep/value eq '{create_key}')"
        );
        let page = send(
            self.request(Method::GET, format!("{}/me/contacts", self.base))
                .query(&[
                    ("$filter", filter.as_str()),
                    ("$select", GRAPH_SELECT),
                    ("$expand", GRAPH_EXPAND),
                ]),
        )
        .await?;
        Ok(page["value"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(graph_contact_to_card))
    }

    pub async fn create(
        &self,
        fields: &CardFields,
        create_key: &str,
    ) -> Result<Written, RemoteError> {
        let contact = send(
            self.request(Method::POST, format!("{}/me/contacts", self.base))
                .json(&graph_create_body(fields, create_key)?),
        )
        .await?;
        Ok(Written {
            remote_id: text(&contact, "id")
                .ok_or_else(|| RemoteError::Permanent("contact response had no id".into()))?,
            etag: text(&contact, "@odata.etag"),
            raw: Some(contact.to_string()),
        })
    }

    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        raw: &str,
        base: &CardFields,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let contact: Value = serde_json::from_str(raw)
            .map_err(|_| RemoteError::Permanent("stored contact was unreadable".into()))?;
        let Some(body) = graph_update_body(&contact, base, fields)? else {
            return Ok(Written {
                remote_id: remote_id.to_owned(),
                etag: etag.map(str::to_owned),
                raw: Some(raw.to_owned()),
            });
        };
        let mut request = self
            .request(
                Method::PATCH,
                format!("{}/me/contacts/{remote_id}", self.base),
            )
            .json(&body);
        if let Some(etag) = etag {
            request = request.header(header::IF_MATCH, etag);
        }
        let updated = send(request).await?;
        Ok(Written {
            remote_id: remote_id.to_owned(),
            etag: text(&updated, "@odata.etag"),
            raw: Some(updated.to_string()),
        })
    }

    /// Deleted against the etag the delete was decided on; a contact that has
    /// changed since answers 412.
    pub async fn delete(&self, remote_id: &str, etag: Option<&str>) -> Result<(), RemoteError> {
        let Some(etag) = etag.filter(|etag| !etag.trim().is_empty()) else {
            return Err(RemoteError::Conflict);
        };
        send(
            self.request(
                Method::DELETE,
                format!("{}/me/contacts/{remote_id}", self.base),
            )
            .header(header::IF_MATCH, etag),
        )
        .await
        .map(|_| ())
    }
}
