//! CardDAV cards: whole vCards with their etags, and write-back.
//!
//! The collection listing in `dav.rs` only needs addresses; this module keeps
//! the href and etag next to each card so an edit can be sent with `If-Match`.

use reqwest::{header, Method, StatusCode, Url};

use super::{
    ensure_same_origin, resolve_dav_href, xml_elements, xml_text, DavCollection, DavConfig,
};
use crate::contact_cards::remote::{RemoteCard, RemoteError, Written};
use crate::contact_cards::vcard::{parse_vcards, write_vcard, VcardVersion};
use crate::contact_cards::CardFields;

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

pub(super) fn entry_to_card(entry: &CardEntry) -> Option<RemoteCard> {
    let href = entry.href.clone()?;
    let parsed = parse_vcards(&entry.data).into_iter().next()?;
    let mut extra = parsed.extra;
    if let Some(uid) = parsed.uid {
        extra.insert(0, format!("{UID_PREFIX}{uid}"));
    }
    Some(RemoteCard {
        remote_id: href,
        etag: entry.etag.clone(),
        fields: parsed.fields,
        extra,
    })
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
        let mut request = self
            .client
            .request(Method::PUT, url.clone())
            .basic_auth(&self.config.username, Some(&self.config.password))
            .header(header::CONTENT_TYPE, "text/vcard; charset=utf-8")
            .body(body);
        request = match (create, etag.filter(|value| !value.trim().is_empty())) {
            (false, Some(etag)) => request.header(header::IF_MATCH, etag),
            (true, _) => request.header(header::IF_NONE_MATCH, "*"),
            (false, None) => request,
        };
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
        let data = response.text().await.map_err(|error| {
            RemoteError::Transient(format!("CardDAV read failed: {}", error.without_url()))
        })?;
        entry_to_card(&CardEntry {
            href: Some(url.to_string()),
            etag,
            data,
        })
        .ok_or_else(|| RemoteError::Permanent("CardDAV card could not be read".into()))
    }

    /// Create a card in `collection`; the resource name is the card's UID.
    pub async fn create(
        &self,
        collection: &Url,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let uid = uuid::Uuid::new_v4().to_string();
        let base = if collection.path().ends_with('/') {
            collection.clone()
        } else {
            let mut base = collection.clone();
            base.set_path(&format!("{}/", collection.path()));
            base
        };
        let url = base
            .join(&format!("{uid}.vcf"))
            .map_err(|error| RemoteError::Permanent(error.to_string()))?;
        let etag = self
            .put(
                &url,
                write_vcard(fields, &uid, &[], VcardVersion::V3),
                true,
                None,
            )
            .await?;
        Ok(Written {
            remote_id: url.to_string(),
            etag,
        })
    }

    pub async fn update(
        &self,
        remote_id: &str,
        etag: Option<&str>,
        fields: &CardFields,
        extra: &[String],
    ) -> Result<Written, RemoteError> {
        let url = self.url(remote_id)?;
        let (uid, rest) = split_uid(extra);
        let uid = uid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let etag = self
            .put(
                &url,
                write_vcard(fields, &uid, &rest, VcardVersion::V3),
                false,
                etag,
            )
            .await?;
        Ok(Written {
            remote_id: url.to_string(),
            etag,
        })
    }

    /// A precondition failure on delete is retried without it: the user asked
    /// for the card to go, whatever changed on the server.
    pub async fn delete(&self, remote_id: &str, etag: Option<&str>) -> Result<(), RemoteError> {
        let url = self.url(remote_id)?;
        let mut etag = etag.filter(|value| !value.trim().is_empty());
        loop {
            let mut request = self
                .client
                .delete(url.clone())
                .basic_auth(&self.config.username, Some(&self.config.password));
            if let Some(value) = etag {
                request = request.header(header::IF_MATCH, value);
            }
            let response = request.send().await.map_err(|error| {
                RemoteError::Transient(format!("CardDAV delete failed: {}", error.without_url()))
            })?;
            match response.status() {
                status if status.is_success() => return Ok(()),
                StatusCode::NOT_FOUND | StatusCode::GONE => return Ok(()),
                StatusCode::PRECONDITION_FAILED if etag.is_some() => etag = None,
                status => return Err(map_status(status, "delete")),
            }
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
