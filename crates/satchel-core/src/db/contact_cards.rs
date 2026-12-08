//! Persistence for address-book cards (see [`crate::contact_cards`]).
//!
//! A card owns its addresses through `contact_card_emails`; every address is
//! mirrored as a row of `contacts` (`card_id` set) so ranking and autocomplete
//! keep working on one email-keyed table and find secondary addresses.

use std::collections::HashMap;

use sqlx::{FromRow, SqliteConnection, SqlitePool};
use thiserror::Error;

use crate::contact_cards::{CardAddress, CardEmail, CardFields, CardPhone};

const CARD_LIST_LIMIT: i64 = 5000;

#[derive(Debug, Error)]
pub enum CardError {
    #[error("contact card not found")]
    NotFound,
    /// An address already belongs to another card.
    #[error("contact email is used by another card")]
    EmailInUse(String),
    #[error("contact needs a name or an email address")]
    Empty,
    /// The account has no address book this app can write to.
    #[error("account has no writable address book")]
    AccountUnsupported,
    /// The stored sign-in lacks the contacts write grant.
    #[error("contacts write permission is missing")]
    WritePermissionRequired,
    /// Edits wait until the user picks a side.
    #[error("contact conflict is unresolved")]
    ConflictUnresolved,
    #[error("contact write could not be queued")]
    Queue(String),
    #[error("contact card persistence failed")]
    Persistence(#[source] sqlx::Error),
}

impl From<sqlx::Error> for CardError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactCard {
    pub id: String,
    pub account_id: Option<String>,
    pub provider: String,
    pub remote_id: Option<String>,
    pub etag: Option<String>,
    pub fields: CardFields,
    pub sync_state: String,
    pub revision: i64,
    pub sync_error: Option<String>,
    /// The server's version while the card is in conflict.
    pub conflict: Option<CardFields>,
    pub base: Option<CardFields>,
    pub vcard_extra: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(FromRow)]
struct CardRow {
    id: String,
    account_id: Option<String>,
    provider: String,
    remote_id: Option<String>,
    etag: Option<String>,
    display_name: Option<String>,
    given_name: Option<String>,
    family_name: Option<String>,
    organization: Option<String>,
    job_title: Option<String>,
    birthday: Option<String>,
    notes: Option<String>,
    categories: String,
    sync_state: String,
    revision: i64,
    base_json: Option<String>,
    conflict_json: Option<String>,
    sync_error: Option<String>,
    vcard_extra: Option<String>,
    created_at: String,
    updated_at: String,
}

const CARD_COLUMNS: &str = "id, account_id, provider, remote_id, etag, display_name, given_name, family_name, organization, job_title, birthday, notes, categories, sync_state, revision, base_json, conflict_json, sync_error, vcard_extra, created_at, updated_at";

#[derive(Default)]
struct Children {
    emails: Vec<CardEmail>,
    phones: Vec<CardPhone>,
    addresses: Vec<CardAddress>,
}

impl CardRow {
    fn into_card(self, children: Children) -> ContactCard {
        let categories: Vec<String> = serde_json::from_str(&self.categories).unwrap_or_default();
        ContactCard {
            id: self.id,
            account_id: self.account_id,
            provider: self.provider,
            remote_id: self.remote_id,
            etag: self.etag,
            fields: CardFields {
                display_name: self.display_name,
                given_name: self.given_name,
                family_name: self.family_name,
                organization: self.organization,
                job_title: self.job_title,
                birthday: self.birthday,
                notes: self.notes,
                emails: children.emails,
                phones: children.phones,
                addresses: children.addresses,
                categories,
            },
            sync_state: self.sync_state,
            revision: self.revision,
            sync_error: self.sync_error,
            conflict: self
                .conflict_json
                .and_then(|json| serde_json::from_str(&json).ok()),
            base: self
                .base_json
                .and_then(|json| serde_json::from_str(&json).ok()),
            vcard_extra: self
                .vcard_extra
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

async fn load_children(
    conn: &mut SqliteConnection,
    only: Option<&str>,
) -> Result<HashMap<String, Children>, sqlx::Error> {
    let filter = if only.is_some() {
        " WHERE card_id = ?"
    } else {
        ""
    };
    let mut out: HashMap<String, Children> = HashMap::new();

    let sql = format!("SELECT card_id, email, kind, is_primary FROM contact_card_emails{filter} ORDER BY card_id, position");
    let mut query = sqlx::query_as::<_, (String, String, Option<String>, i64)>(&sql);
    if let Some(id) = only {
        query = query.bind(id);
    }
    for (card_id, value, kind, primary) in query.fetch_all(&mut *conn).await? {
        out.entry(card_id).or_default().emails.push(CardEmail {
            value,
            kind,
            primary: primary != 0,
        });
    }

    let sql = format!(
        "SELECT card_id, phone, kind FROM contact_card_phones{filter} ORDER BY card_id, position"
    );
    let mut query = sqlx::query_as::<_, (String, String, Option<String>)>(&sql);
    if let Some(id) = only {
        query = query.bind(id);
    }
    for (card_id, value, kind) in query.fetch_all(&mut *conn).await? {
        out.entry(card_id)
            .or_default()
            .phones
            .push(CardPhone { value, kind });
    }

    type AddressRow = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let sql = format!("SELECT card_id, kind, street, city, region, postal_code, country FROM contact_card_addresses{filter} ORDER BY card_id, position");
    let mut query = sqlx::query_as::<_, AddressRow>(&sql);
    if let Some(id) = only {
        query = query.bind(id);
    }
    for (card_id, kind, street, city, region, postal_code, country) in
        query.fetch_all(&mut *conn).await?
    {
        out.entry(card_id).or_default().addresses.push(CardAddress {
            kind,
            street,
            city,
            region,
            postal_code,
            country,
        });
    }
    Ok(out)
}

pub async fn get(conn: &mut SqliteConnection, id: &str) -> Result<Option<ContactCard>, CardError> {
    let row = sqlx::query_as::<_, CardRow>(&format!(
        "SELECT {CARD_COLUMNS} FROM contact_cards WHERE id = ?"
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let children = load_children(conn, Some(id))
        .await?
        .remove(id)
        .unwrap_or_default();
    Ok(Some(row.into_card(children)))
}

pub async fn find_by_remote(
    conn: &mut SqliteConnection,
    account_id: &str,
    remote_id: &str,
) -> Result<Option<ContactCard>, CardError> {
    let id: Option<String> =
        sqlx::query_scalar("SELECT id FROM contact_cards WHERE account_id = ? AND remote_id = ?")
            .bind(account_id)
            .bind(remote_id)
            .fetch_optional(&mut *conn)
            .await?;
    match id {
        Some(id) => get(conn, &id).await,
        None => Ok(None),
    }
}

/// The card that owns `email`, if any.
pub async fn find_by_email(
    conn: &mut SqliteConnection,
    email: &str,
) -> Result<Option<String>, CardError> {
    Ok(
        sqlx::query_scalar("SELECT card_id FROM contacts WHERE email = ? AND card_id IS NOT NULL")
            .bind(email)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<ContactCard>, CardError> {
    let mut conn = pool.acquire().await?;
    let rows = sqlx::query_as::<_, CardRow>(&format!(
        "SELECT {CARD_COLUMNS} FROM contact_cards ORDER BY COALESCE(display_name, family_name, given_name, '') COLLATE NOCASE LIMIT {CARD_LIST_LIMIT}"
    ))
    .fetch_all(&mut *conn)
    .await?;
    let mut children = load_children(&mut conn, None).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kids = children.remove(&row.id).unwrap_or_default();
            row.into_card(kids)
        })
        .collect())
}

/// Cards of `account_id` that have unsent changes.
pub async fn dirty_ids(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<Vec<String>, CardError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM contact_cards WHERE account_id = ? AND sync_state IN ('pending', 'failed')",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?)
}

async fn replace_children(
    conn: &mut SqliteConnection,
    card_id: &str,
    fields: &CardFields,
) -> Result<(), sqlx::Error> {
    for table in [
        "contact_card_emails",
        "contact_card_phones",
        "contact_card_addresses",
    ] {
        sqlx::query(&format!("DELETE FROM {table} WHERE card_id = ?"))
            .bind(card_id)
            .execute(&mut *conn)
            .await?;
    }
    for (position, email) in fields.emails.iter().enumerate() {
        sqlx::query("INSERT INTO contact_card_emails (card_id, position, email, kind, is_primary) VALUES (?, ?, ?, ?, ?)")
            .bind(card_id)
            .bind(position as i64)
            .bind(&email.value)
            .bind(email.kind.as_deref())
            .bind(i64::from(email.primary))
            .execute(&mut *conn)
            .await?;
    }
    for (position, phone) in fields.phones.iter().enumerate() {
        sqlx::query(
            "INSERT INTO contact_card_phones (card_id, position, phone, kind) VALUES (?, ?, ?, ?)",
        )
        .bind(card_id)
        .bind(position as i64)
        .bind(&phone.value)
        .bind(phone.kind.as_deref())
        .execute(&mut *conn)
        .await?;
    }
    for (position, address) in fields.addresses.iter().enumerate() {
        sqlx::query("INSERT INTO contact_card_addresses (card_id, position, kind, street, city, region, postal_code, country) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(card_id)
            .bind(position as i64)
            .bind(address.kind.as_deref())
            .bind(address.street.as_deref())
            .bind(address.city.as_deref())
            .bind(address.region.as_deref())
            .bind(address.postal_code.as_deref())
            .bind(address.country.as_deref())
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Mirror the card's addresses into `contacts`. An address owned by another
/// card is left alone; `strict` turns that into an error (a local edit)
/// instead of a skip (a pull, where two accounts may hold the same person).
async fn link_contacts(
    conn: &mut SqliteConnection,
    card_id: &str,
    fields: &CardFields,
    strict: bool,
) -> Result<(), CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let label = fields.label();
    let mut linked = Vec::new();
    for email in &fields.emails {
        if let Some(owner) = find_by_email(conn, &email.value).await? {
            if owner != card_id {
                if strict {
                    return Err(CardError::EmailInUse(email.value.clone()));
                }
                continue;
            }
        }
        sqlx::query(
            "INSERT INTO contacts (id, email, display_name, notes, frequency, created_at, updated_at, card_id)
             VALUES (?, ?, ?, ?, 0, ?, ?, ?)
             ON CONFLICT(email) DO UPDATE SET
                display_name = COALESCE(excluded.display_name, contacts.display_name),
                notes = excluded.notes,
                card_id = excluded.card_id,
                updated_at = excluded.updated_at",
        )
        .bind(format!("contact-{}", uuid::Uuid::new_v4()))
        .bind(&email.value)
        .bind(label.as_deref())
        .bind(fields.notes.as_deref())
        .bind(&now)
        .bind(&now)
        .bind(card_id)
        .execute(&mut *conn)
        .await?;
        linked.push(email.value.clone());
    }
    // Addresses dropped from the card stay as plain correspondents.
    sqlx::query(
        "UPDATE contacts SET card_id = NULL WHERE card_id = ?1
           AND email NOT IN (SELECT value FROM json_each(?2))",
    )
    .bind(card_id)
    .bind(serde_json::to_string(&linked).unwrap_or_else(|_| "[]".into()))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

fn json_or_null<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".into())
}

pub struct NewCard<'a> {
    pub id: &'a str,
    pub account_id: Option<&'a str>,
    pub provider: &'a str,
    pub remote_id: Option<&'a str>,
    pub etag: Option<&'a str>,
    pub fields: &'a CardFields,
    pub sync_state: &'a str,
    pub extra: &'a [String],
    pub strict: bool,
}

pub async fn insert(conn: &mut SqliteConnection, card: NewCard<'_>) -> Result<(), CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let fields = card.fields;
    let base = (card.sync_state == "synced").then(|| json_or_null(fields));
    sqlx::query(
        "INSERT INTO contact_cards
            (id, account_id, provider, remote_id, etag, display_name, given_name, family_name, organization,
             job_title, birthday, notes, categories, sync_state, revision, base_json, vcard_extra, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?)",
    )
    .bind(card.id)
    .bind(card.account_id)
    .bind(card.provider)
    .bind(card.remote_id)
    .bind(card.etag)
    .bind(fields.display_name.as_deref())
    .bind(fields.given_name.as_deref())
    .bind(fields.family_name.as_deref())
    .bind(fields.organization.as_deref())
    .bind(fields.job_title.as_deref())
    .bind(fields.birthday.as_deref())
    .bind(fields.notes.as_deref())
    .bind(json_or_null(&fields.categories))
    .bind(card.sync_state)
    .bind(base)
    .bind((!card.extra.is_empty()).then(|| json_or_null(&card.extra)))
    .bind(&now)
    .bind(&now)
    .execute(&mut *conn)
    .await?;
    replace_children(conn, card.id, fields).await?;
    link_contacts(conn, card.id, fields, card.strict).await
}

/// A local edit: new fields, `revision + 1`, and the given sync state.
pub async fn update_fields(
    conn: &mut SqliteConnection,
    id: &str,
    fields: &CardFields,
    sync_state: &str,
    strict: bool,
) -> Result<i64, CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let revision: Option<i64> = sqlx::query_scalar(
        "UPDATE contact_cards SET display_name = ?, given_name = ?, family_name = ?, organization = ?,
             job_title = ?, birthday = ?, notes = ?, categories = ?, sync_state = ?, sync_error = NULL,
             revision = revision + 1, updated_at = ?
         WHERE id = ? RETURNING revision",
    )
    .bind(fields.display_name.as_deref())
    .bind(fields.given_name.as_deref())
    .bind(fields.family_name.as_deref())
    .bind(fields.organization.as_deref())
    .bind(fields.job_title.as_deref())
    .bind(fields.birthday.as_deref())
    .bind(fields.notes.as_deref())
    .bind(json_or_null(&fields.categories))
    .bind(sync_state)
    .bind(&now)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let revision = revision.ok_or(CardError::NotFound)?;
    replace_children(conn, id, fields).await?;
    link_contacts(conn, id, fields, strict).await?;
    Ok(revision)
}

/// Take the server's state as the card's: used by a pull of an unchanged
/// card, by a conflict resolved for the server, and by the merge result's base.
pub async fn apply_remote(
    conn: &mut SqliteConnection,
    id: &str,
    fields: &CardFields,
    etag: Option<&str>,
    extra: &[String],
) -> Result<(), CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let changed = sqlx::query(
        "UPDATE contact_cards SET display_name = ?, given_name = ?, family_name = ?, organization = ?,
             job_title = ?, birthday = ?, notes = ?, categories = ?, etag = ?, sync_state = 'synced',
             sync_error = NULL, conflict_json = NULL, base_json = ?, vcard_extra = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(fields.display_name.as_deref())
    .bind(fields.given_name.as_deref())
    .bind(fields.family_name.as_deref())
    .bind(fields.organization.as_deref())
    .bind(fields.job_title.as_deref())
    .bind(fields.birthday.as_deref())
    .bind(fields.notes.as_deref())
    .bind(json_or_null(&fields.categories))
    .bind(etag)
    .bind(json_or_null(fields))
    .bind((!extra.is_empty()).then(|| json_or_null(&extra)))
    .bind(&now)
    .bind(id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(CardError::NotFound);
    }
    replace_children(conn, id, fields).await?;
    link_contacts(conn, id, fields, false).await
}

/// The write reached the server. Only the revision that was sent becomes
/// synced; a newer local edit stays pending. Returns whether it matched.
pub async fn mark_synced(
    conn: &mut SqliteConnection,
    id: &str,
    sent_revision: i64,
    remote_id: &str,
    etag: Option<&str>,
    sent: &CardFields,
    extra: &[String],
) -> Result<bool, CardError> {
    let matched = sqlx::query(
        "UPDATE contact_cards SET sync_state = 'synced', sync_error = NULL, conflict_json = NULL,
             remote_id = ?, etag = ?, base_json = ?, vcard_extra = COALESCE(?, vcard_extra)
         WHERE id = ? AND revision = ?",
    )
    .bind(remote_id)
    .bind(etag)
    .bind(json_or_null(sent))
    .bind((!extra.is_empty()).then(|| json_or_null(&extra)))
    .bind(id)
    .bind(sent_revision)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if !matched {
        // Keep the new identity and etag so the next write is an update.
        sqlx::query("UPDATE contact_cards SET remote_id = ?, etag = ?, base_json = ? WHERE id = ?")
            .bind(remote_id)
            .bind(etag)
            .bind(json_or_null(sent))
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(matched)
}

pub async fn set_conflict(
    conn: &mut SqliteConnection,
    id: &str,
    remote: &CardFields,
    etag: Option<&str>,
) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET sync_state = 'conflict', conflict_json = ?, etag = COALESCE(?, etag), sync_error = NULL WHERE id = ?",
    )
    .bind(json_or_null(remote))
    .bind(etag)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn set_failed(
    conn: &mut SqliteConnection,
    id: &str,
    error: &str,
) -> Result<(), CardError> {
    sqlx::query("UPDATE contact_cards SET sync_state = 'failed', sync_error = ? WHERE id = ? AND sync_state = 'pending'")
        .bind(error)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Remove the card; its addresses stay as plain correspondents when mail
/// history gave them a ranking, otherwise they go with it.
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query(
        "DELETE FROM contacts WHERE card_id = ? AND frequency = 0 AND last_contacted IS NULL",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE contacts SET card_id = NULL WHERE card_id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM contact_cards WHERE id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn add_tombstone(
    conn: &mut SqliteConnection,
    account_id: &str,
    remote_id: &str,
) -> Result<(), CardError> {
    sqlx::query("INSERT OR IGNORE INTO contact_card_tombstones (account_id, remote_id, created_at) VALUES (?, ?, ?)")
        .bind(account_id)
        .bind(remote_id)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn remove_tombstone(
    conn: &mut SqliteConnection,
    account_id: &str,
    remote_id: &str,
) -> Result<(), CardError> {
    sqlx::query("DELETE FROM contact_card_tombstones WHERE account_id = ? AND remote_id = ?")
        .bind(account_id)
        .bind(remote_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn tombstones(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<std::collections::HashSet<String>, CardError> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT remote_id FROM contact_card_tombstones WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect())
}

/// Remote ids of the account's cards that a full listing no longer contains
/// and that carry no unsent change: deleted on the server.
pub async fn remote_ids(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<Vec<(String, String, String)>, CardError> {
    Ok(sqlx::query_as::<_, (String, String, String)>(
        "SELECT id, remote_id, sync_state FROM contact_cards WHERE account_id = ? AND remote_id IS NOT NULL",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?)
}

/// Make `remote` the agreed state for a card that keeps its local edits:
/// the next write is sent against this etag and merged against these fields.
pub async fn rebase(
    conn: &mut SqliteConnection,
    id: &str,
    remote: &CardFields,
    etag: Option<&str>,
    extra: &[String],
) -> Result<(), CardError> {
    sqlx::query("UPDATE contact_cards SET base_json = ?, etag = ?, vcard_extra = COALESCE(?, vcard_extra) WHERE id = ?")
        .bind(json_or_null(remote))
        .bind(etag)
        .bind((!extra.is_empty()).then(|| json_or_null(&extra)))
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Forget the server identity: the next write creates the card again.
pub async fn detach_remote(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET remote_id = NULL, etag = NULL, base_json = NULL WHERE id = ?",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Back to waiting for the queue (a retry, or "keep mine" after a conflict).
pub async fn set_pending(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query("UPDATE contact_cards SET sync_state = 'pending', sync_error = NULL, conflict_json = NULL, revision = revision + 1 WHERE id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}
