//! Google People and Microsoft Graph contact requests: reading whole cards,
//! and writing them back with the server's etag as precondition.
//!
//! Base URLs are parameters so the request building and the conflict mapping
//! run against a fake server in tests.

use std::time::Duration;

use reqwest::{header, Method, RequestBuilder, Response, StatusCode};
use serde_json::{json, Value};

use super::{
    clean, normalize_birthday, normalize_kind, CardAddress, CardEmail, CardFields, CardPhone,
};

pub const GOOGLE_PEOPLE_BASE: &str = "https://people.googleapis.com/v1";
pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";

/// Person fields this module reads and writes. Google clears a field that is
/// in the update mask but absent from the body, so the mask lists them all.
const GOOGLE_FIELDS: &str =
    "names,emailAddresses,phoneNumbers,organizations,birthdays,addresses,biographies";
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
}

/// What a write answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub remote_id: String,
    pub etag: Option<String>,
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
    let body = response.text().await.unwrap_or_default();
    match status {
        StatusCode::PRECONDITION_FAILED | StatusCode::CONFLICT => RemoteError::Conflict,
        StatusCode::BAD_REQUEST if body.contains("FAILED_PRECONDITION") => RemoteError::Conflict,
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
    let text = response.text().await.map_err(transport)?;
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
    }
    .normalized();
    Some(RemoteCard {
        remote_id,
        etag: text(person, "etag"),
        fields,
        extra: Vec::new(),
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

pub fn google_card_body(fields: &CardFields, etag: Option<&str>) -> Value {
    let mut body = serde_json::Map::new();
    if let Some(etag) = etag {
        body.insert("etag".into(), json!(etag));
    }
    let typed = |value: Value, kind: Option<&str>, key: &str| {
        let mut value = value;
        let kind = google_type(kind);
        if !kind.is_null() {
            value[key] = kind;
        }
        value
    };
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
                    .map(|email| {
                        typed(
                            json!({ "value": email.value }),
                            email.kind.as_deref(),
                            "type",
                        )
                    })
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
                    .map(|phone| {
                        typed(
                            json!({ "value": phone.value }),
                            phone.kind.as_deref(),
                            "type",
                        )
                    })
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
    if let Some(birthday) = &fields.birthday {
        let (year, rest) = match birthday.strip_prefix("--") {
            Some(rest) => (None, rest.to_owned()),
            None => (
                birthday.get(0..4).and_then(|year| year.parse::<u32>().ok()),
                birthday[5..].to_owned(),
            ),
        };
        if let Some((month, day)) = rest.split_once('-') {
            let (month, day) = (
                month.parse::<u32>().unwrap_or(1),
                day.parse::<u32>().unwrap_or(1),
            );
            let mut date = json!({ "month": month, "day": day });
            if let Some(year) = year {
                date["year"] = json!(year);
            }
            body.insert("birthdays".into(), json!([{ "date": date }]));
        }
    }
    if !fields.addresses.is_empty() {
        body.insert(
            "addresses".into(),
            Value::Array(
                fields
                    .addresses
                    .iter()
                    .map(|address| {
                        typed(
                            json!({
                                "streetAddress": address.street,
                                "city": address.city,
                                "region": address.region,
                                "postalCode": address.postal_code,
                                "country": address.country,
                            }),
                            address.kind.as_deref(),
                            "type",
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
    Value::Object(body)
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
                .query(&[("personFields", GOOGLE_FIELDS), ("pageSize", "1000")]);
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
                .query(&[("personFields", GOOGLE_FIELDS)]),
        )
        .await?;
        google_person_to_card(&person)
            .ok_or_else(|| RemoteError::Permanent("contact response had no resource name".into()))
    }

    pub async fn create(&self, fields: &CardFields) -> Result<Written, RemoteError> {
        let person = send(
            self.request(Method::POST, format!("{}/people:createContact", self.base))
                .query(&[("personFields", GOOGLE_FIELDS)])
                .json(&google_card_body(fields, None)),
        )
        .await?;
        Ok(Written {
            remote_id: text(&person, "resourceName").ok_or_else(|| {
                RemoteError::Permanent("contact response had no resource name".into())
            })?,
            etag: text(&person, "etag"),
        })
    }

    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let person = send(
            self.request(
                Method::PATCH,
                format!("{}/{remote_id}:updateContact", self.base),
            )
            .query(&[
                ("updatePersonFields", GOOGLE_FIELDS),
                ("personFields", GOOGLE_FIELDS),
            ])
            .json(&google_card_body(fields, etag)),
        )
        .await?;
        Ok(Written {
            remote_id: remote_id.to_owned(),
            etag: text(&person, "etag"),
        })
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
    }
    .normalized();
    Some(RemoteCard {
        remote_id,
        etag: text(contact, "@odata.etag"),
        fields,
        extra: Vec::new(),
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
pub fn graph_card_body(fields: &CardFields) -> Result<Value, RemoteError> {
    if fields.emails.len() > GRAPH_MAX_EMAILS {
        return Err(RemoteError::Permanent(
            "backend.errors.contactGraphEmailLimit".into(),
        ));
    }
    let mut mobile = None;
    let (mut home, mut business) = (Vec::new(), Vec::new());
    for phone in &fields.phones {
        match phone.kind.as_deref() {
            Some("mobile") if mobile.is_none() => mobile = Some(phone.value.clone()),
            Some("mobile" | "home") => home.push(phone.value.clone()),
            _ => business.push(phone.value.clone()),
        }
    }
    let address = |kind: &str| {
        fields
            .addresses
            .iter()
            .find(|address| address.kind.as_deref() == Some(kind))
    };
    // An address with another or no kind takes the first free slot.
    let mut slots = [address("home"), address("work"), address("other")];
    for extra in fields
        .addresses
        .iter()
        .filter(|address| !matches!(address.kind.as_deref(), Some("home" | "work" | "other")))
    {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(extra);
        }
    }
    let birthday = fields
        .birthday
        .as_deref()
        .map(|birthday| match birthday.strip_prefix("--") {
            Some(rest) => format!("0001-{rest}T00:00:00Z"),
            None => format!("{birthday}T00:00:00Z"),
        });
    Ok(json!({
        "displayName": fields.display_name,
        "givenName": fields.given_name,
        "surname": fields.family_name,
        "companyName": fields.organization,
        "jobTitle": fields.job_title,
        "birthday": birthday,
        "personalNotes": fields.notes.clone().unwrap_or_default(),
        "categories": fields.categories,
        "emailAddresses": fields.emails.iter().map(|email| json!({"address": email.value, "name": fields.label().unwrap_or_else(|| email.value.clone())})).collect::<Vec<_>>(),
        "businessPhones": business,
        "homePhones": home,
        "mobilePhone": mobile,
        "homeAddress": graph_address_body(slots[0]),
        "businessAddress": graph_address_body(slots[1]),
        "otherAddress": graph_address_body(slots[2]),
    }))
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
        let mut next = Some(format!(
            "{}/me/contacts?$select={GRAPH_SELECT}&$top=100",
            self.base
        ));
        while let Some(url) = next.take() {
            let page = send(self.request(Method::GET, url)).await?;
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
        }
        Ok(cards)
    }

    pub async fn get(&self, remote_id: &str) -> Result<RemoteCard, RemoteError> {
        let contact = send(
            self.request(
                Method::GET,
                format!("{}/me/contacts/{remote_id}", self.base),
            )
            .query(&[("$select", GRAPH_SELECT)]),
        )
        .await?;
        graph_contact_to_card(&contact)
            .ok_or_else(|| RemoteError::Permanent("contact response had no id".into()))
    }

    pub async fn create(&self, fields: &CardFields) -> Result<Written, RemoteError> {
        let contact = send(
            self.request(Method::POST, format!("{}/me/contacts", self.base))
                .json(&graph_card_body(fields)?),
        )
        .await?;
        Ok(Written {
            remote_id: text(&contact, "id")
                .ok_or_else(|| RemoteError::Permanent("contact response had no id".into()))?,
            etag: text(&contact, "@odata.etag"),
        })
    }

    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let mut request = self
            .request(
                Method::PATCH,
                format!("{}/me/contacts/{remote_id}", self.base),
            )
            .json(&graph_card_body(fields)?);
        if let Some(etag) = etag {
            request = request.header(header::IF_MATCH, etag);
        }
        let contact = send(request).await?;
        Ok(Written {
            remote_id: remote_id.to_owned(),
            etag: text(&contact, "@odata.etag"),
        })
    }

    pub async fn delete(&self, remote_id: &str) -> Result<(), RemoteError> {
        send(self.request(
            Method::DELETE,
            format!("{}/me/contacts/{remote_id}", self.base),
        ))
        .await
        .map(|_| ())
    }
}
