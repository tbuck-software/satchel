//! CardDAV cards: whole vCards with their etags, and write-back.
//!
//! The collection listing in `dav.rs` only needs addresses; this module keeps
//! the href and etag next to each card so an edit can be sent with `If-Match`.

use reqwest::{header, Method, StatusCode, Url};

use super::{
    ensure_same_origin, resolve_dav_href, xml_elements, xml_text, DavCollection, DavConfig,
};
use crate::contact_cards::remote::{RemoteCard, RemoteError, Written};
use crate::contact_cards::vcard::{
    parse_vcards_bytes, patch_vcard, write_vcard, ParsedCard, VcardVersion, MAX_CARD_BYTES,
};
use crate::contact_cards::CardFields;
use crate::utils::http::LimitedReadError;

/// One `address-data` answer.
pub(super) struct CardEntry {
    pub href: Option<String>,
    pub etag: Option<String>,
    pub data: String,
}

pub(super) fn extract_entries(xml: &str, base: &Url) -> Vec<CardEntry> {
    xml_elements(xml, "response")
        .into_iter()
        .filter_map(|response| {
            let data = xml_text(&response, "address-data")?;
            let href = xml_text(&response, "href")
                .and_then(|href| resolve_dav_href(base, &href).ok())
                .map(|url| url.to_string());
            Some(CardEntry {
                href,
                etag: xml_text(&response, "getetag").filter(|etag| !etag.is_empty()),
                data,
            })
        })
        .collect()
}

/// The UID travels in `extra` so a write-back keeps the card's identity.
const UID_PREFIX: &str = "UID:";

/// Carries the create key, so a lost create is only ever taken for its own card.
const MARKER_PROPERTY: &str = "X-SATCHEL-ID";

fn marker_of(extra: &[String]) -> Option<String> {
    extra.iter().find_map(|line| {
        let (head, value) = line.split_once(':')?;
        let name = head.split(';').next()?.rsplit('.').next()?;
        name.trim()
            .eq_ignore_ascii_case(MARKER_PROPERTY)
            .then(|| value.trim().to_owned())
    })
}

fn remote_card(href: String, etag: Option<String>, parsed: ParsedCard, raw: String) -> RemoteCard {
    let mut extra = parsed.extra;
    // Cards created before the marker carried the key as their UID only.
    let create_key = marker_of(&extra).or_else(|| parsed.uid.clone());
    if let Some(uid) = parsed.uid {
        extra.insert(0, format!("{UID_PREFIX}{uid}"));
    }
    RemoteCard {
        remote_id: href,
        etag,
        fields: parsed.fields,
        extra,
        raw: Some(raw),
        create_key,
    }
}

pub(super) fn entry_to_card(entry: &CardEntry) -> Option<RemoteCard> {
    let href = entry.href.clone()?;
    let parsed = parse_vcards_bytes(entry.data.as_bytes())
        .cards
        .into_iter()
        .next()?;
    Some(remote_card(
        href,
        entry.etag.clone(),
        parsed,
        entry.data.clone(),
    ))
}

/// The href of an entry whose card could not be read (over a parser bound):
/// it is still on the server, so a pull must not take it for deleted.
pub(super) fn entry_href_if_unreadable(entry: &CardEntry) -> Option<String> {
    match entry_to_card(entry) {
        Some(_) => None,
        None => entry.href.clone(),
    }
}

fn split_uid(extra: &[String]) -> (Option<String>, Vec<String>) {
    let uid = extra
        .iter()
        .find_map(|line| line.strip_prefix(UID_PREFIX))
        .map(str::to_owned);
    let rest = extra
        .iter()
        .filter(|line| !line.starts_with(UID_PREFIX))
        .cloned()
        .collect();
    (uid, rest)
}

/// A server answer read up to a bound; a larger one is refused, not truncated.
async fn read_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, RemoteError> {
    crate::utils::http::read_limited(response, limit)
        .await
        .map_err(|error| match error {
            LimitedReadError::TooLarge => {
                RemoteError::Permanent("backend.errors.contactTooLarge".into())
            }
            LimitedReadError::Transport(error) => {
                RemoteError::Transient(format!("CardDAV read failed: {error}"))
            }
        })
}

fn map_status(status: StatusCode, context: &str) -> RemoteError {
    match status {
        StatusCode::PRECONDITION_FAILED => RemoteError::Conflict,
        StatusCode::NOT_FOUND | StatusCode::GONE => RemoteError::NotFound,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => RemoteError::Forbidden,
        StatusCode::TOO_MANY_REQUESTS => RemoteError::RateLimited(None),
        status if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT => {
            RemoteError::Transient(format!("CardDAV {context} failed with status {status}"))
        }
        status => RemoteError::Permanent(format!("CardDAV {context} failed with status {status}")),
    }
}

/// A writable address book: the first that does not say it is read-only.
pub(super) fn writable_collection(collections: &[DavCollection]) -> Option<&DavCollection> {
    collections
        .iter()
        .find(|collection| collection.writable != Some(false))
}

pub struct CardDavClient<'a> {
    pub client: &'a reqwest::Client,
    pub config: &'a DavConfig,
}

impl CardDavClient<'_> {
    fn url(&self, remote_id: &str) -> Result<Url, RemoteError> {
        let server = Url::parse(&self.config.server)
            .map_err(|error| RemoteError::Permanent(error.to_string()))?;
        let url =
            Url::parse(remote_id).map_err(|error| RemoteError::Permanent(error.to_string()))?;
        ensure_same_origin(&server, &url).map_err(RemoteError::Permanent)?;
        Ok(url)
    }

    async fn put(
        &self,
        url: &Url,
        body: String,
        create: bool,
        etag: Option<&str>,
    ) -> Result<Option<String>, RemoteError> {
        // Never an unconditional overwrite: an edit names the etag it was made on.
        let condition = match (create, etag.filter(|value| !value.trim().is_empty())) {
            (false, Some(etag)) => (header::IF_MATCH, etag),
            (true, _) => (header::IF_NONE_MATCH, "*"),
            (false, None) => return Err(RemoteError::Conflict),
        };
        let request = self
            .client
            .request(Method::PUT, url.clone())
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header(header::CONTENT_TYPE, "text/vcard; charset=utf-8")
            .header(condition.0, condition.1)
            .body(body);
        let response = request.send().await.map_err(|error| {
            RemoteError::Transient(format!("CardDAV write failed: {}", error.without_url()))
        })?;
        if !response.status().is_success() {
            return Err(map_status(response.status(), "write"));
        }
        Ok(response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned))
    }

    pub async fn get(&self, remote_id: &str) -> Result<RemoteCard, RemoteError> {
        let url = self.url(remote_id)?;
        let response = self
            .client
            .get(url.clone())
            .basic_auth(&self.config.username, Some(&self.config.password))
            .send()
            .await
            .map_err(|error| {
                RemoteError::Transient(format!("CardDAV read failed: {}", error.without_url()))
            })?;
        if !response.status().is_success() {
            return Err(map_status(response.status(), "read"));
        }
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let data = read_limited(response, MAX_CARD_BYTES).await?;
        let parsed = parse_vcards_bytes(&data)
            .cards
            .into_iter()
            .next()
            .ok_or_else(|| RemoteError::Permanent("CardDAV card could not be read".into()))?;
        Ok(remote_card(
            url.to_string(),
            etag,
            parsed,
            String::from_utf8_lossy(&data).into_owned(),
        ))
    }

    /// The resource a create with this key writes to: chosen before the
    /// request, so a repeat after a lost answer meets the same card.
    fn resource(collection: &Url, create_key: &str) -> Result<Url, RemoteError> {
        let base = if collection.path().ends_with('/') {
            collection.clone()
        } else {
            let mut base = collection.clone();
            base.set_path(&format!("{}/", collection.path()));
            base
        };
        base.join(&format!("{create_key}.vcf"))
            .map_err(|error| RemoteError::Permanent(error.to_string()))
    }

    /// The card an earlier, unanswered create left behind, if it arrived. Another
    /// card at that address is not ours.
    pub async fn find_created(
        &self,
        collection: &Url,
        create_key: &str,
    ) -> Result<Option<RemoteCard>, RemoteError> {
        let url = Self::resource(collection, create_key)?;
        match self.get(url.as_str()).await {
            Ok(card) => {
                Ok(Some(card).filter(|card| card.create_key.as_deref() == Some(create_key)))
            }
            Err(RemoteError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Create a card in `collection`. The key is its UID and resource name; the
    /// request refuses to overwrite, so a repeat cannot duplicate it.
    pub async fn create(
        &self,
        collection: &Url,
        fields: &CardFields,
        create_key: &str,
    ) -> Result<Written, RemoteError> {
        let url = Self::resource(collection, create_key)?;
        let marker = format!("{MARKER_PROPERTY}:{create_key}");
        let body = write_vcard(fields, create_key, &[marker], VcardVersion::V3);
        let etag = self.put(&url, body.clone(), true, None).await?;
        Ok(Written {
            remote_id: url.to_string(),
            etag,
            raw: Some(body),
        })
    }

    /// Edit the card as the server has it. Without an etag there is nothing to
    /// match against, so the caller must read the card first.
    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        raw: &str,
        base: &CardFields,
        fields: &CardFields,
        extra: &[String],
    ) -> Result<Written, RemoteError> {
        let url = self.url(remote_id)?;
        let Some(etag) = etag.filter(|value| !value.trim().is_empty()) else {
            return Err(RemoteError::Conflict);
        };
        let body = match patch_vcard(raw, base, fields) {
            Some(body) => body,
            None => {
                let (uid, rest) = split_uid(extra);
                let uid =
                    uid.ok_or_else(|| RemoteError::Permanent("CardDAV card has no UID".into()))?;
                write_vcard(fields, &uid, &rest, VcardVersion::V3)
            }
        };
        let new_etag = self.put(&url, body.clone(), false, Some(etag)).await?;
        Ok(Written {
            remote_id: url.to_string(),
            etag: new_etag,
            raw: Some(body),
        })
    }

    /// A delete is sent against the etag it was decided on; a card that has
    /// changed since is the user's call, not ours.
    pub async fn delete(&self, remote_id: &str, etag: Option<&str>) -> Result<(), RemoteError> {
        let url = self.url(remote_id)?;
        let Some(etag) = etag.filter(|value| !value.trim().is_empty()) else {
            return Err(RemoteError::Conflict);
        };
        let response = self
            .client
            .delete(url.clone())
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header(header::IF_MATCH, etag)
            .send()
            .await
            .map_err(|error| {
                RemoteError::Transient(format!("CardDAV delete failed: {}", error.without_url()))
            })?;
        match response.status() {
            status if status.is_success() => Ok(()),
            StatusCode::NOT_FOUND | StatusCode::GONE => Ok(()),
            status => Err(map_status(status, "delete")),
        }
    }

    /// The writable address book of the account, for a new card.
    pub async fn writable_book(&self) -> Result<Url, RemoteError> {
        let collections =
            super::discover_collections(self.client, self.config, super::DavKind::AddressBook)
                .await
                .map_err(RemoteError::Transient)?;
        writable_collection(&collections)
            .map(|collection| collection.href.clone())
            .ok_or_else(|| {
                RemoteError::Permanent("backend.errors.contactAddressBookReadOnly".into())
            })
    }
}

/// The account's CardDAV service, if it has one.
pub fn carddav_config(config: &crate::accounts::AccountConfig) -> Option<DavConfig> {
    super::parse_groupware_config(config).carddav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multistatus_yields_cards_with_href_etag_and_uid() {
        let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
 <d:response><d:href>/dav/book/a.vcf</d:href><d:propstat><d:prop>
  <d:getetag>"abc"</d:getetag>
  <c:address-data>BEGIN:VCARD
VERSION:3.0
UID:u-1
FN:Ada
EMAIL:ada@example.test
X-KEEP:1
END:VCARD
</c:address-data></d:prop></d:propstat></d:response>
</d:multistatus>"#;
        let base = Url::parse("https://dav.example.test/dav/book/").unwrap();
        let entries = extract_entries(xml, &base);
        assert_eq!(entries.len(), 1);
        let card = entry_to_card(&entries[0]).unwrap();
        assert_eq!(card.remote_id, "https://dav.example.test/dav/book/a.vcf");
        assert_eq!(card.etag.as_deref(), Some("\"abc\""));
        assert_eq!(card.fields.emails[0].value, "ada@example.test");
        assert_eq!(
            card.extra,
            vec!["UID:u-1".to_owned(), "X-KEEP:1".to_owned()]
        );
        let (uid, rest) = split_uid(&card.extra);
        assert_eq!(
            (uid.as_deref(), rest),
            (Some("u-1"), vec!["X-KEEP:1".to_owned()])
        );
    }
}
