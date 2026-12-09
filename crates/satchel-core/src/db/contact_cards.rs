//! Persistence for address-book cards (see [`crate::contact_cards`]).
//!
//! A card owns its addresses through `contact_card_emails`; every address is
//! mirrored as a row of `contacts` (`card_id` set) so ranking and autocomplete
//! keep working on one email-keyed table and find secondary addresses.

use std::collections::HashMap;

use sqlx::{FromRow, SqliteConnection, SqlitePool};
use thiserror::Error;

use crate::contact_cards::remote::RemoteCard;
use crate::contact_cards::{CardAddress, CardEmail, CardFields, CardPhone};

/// Rows read per query when a whole address book is walked.
pub const CARD_PAGE: i64 = 500;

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
    /// The form was opened on an older version of a card this device has saved since.
    #[error("contact was changed since it was opened")]
    Stale,
    /// A limit the account's provider has that this edit would break; a message key.
    #[error("contact exceeds a provider limit")]
    ProviderLimit(String),
    /// A contact group request that was refused; a message key.
    #[error("contact group request was refused")]
    Group(&'static str),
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
    /// The server's own representation, kept to patch rather than rebuild.
    pub remote_raw: Option<String>,
    /// `upsert`, or `delete` while a delete waits for the server.
    pub pending_op: String,
    /// `changed` or `deleted` while `sync_state` is `conflict`.
    pub conflict_kind: Option<String>,
    pub create_key: Option<String>,
    /// Set before the first create request; an answer may have been lost.
    pub create_sent_at: Option<String>,
    /// What the create request carried, and (CardDAV) the collection it went to.
    pub create_payload: Option<CardFields>,
    pub create_href: Option<String>,
    pub synced_at: Option<String>,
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
    contact_groups: String,
    sync_state: String,
    revision: i64,
    base_json: Option<String>,
    conflict_json: Option<String>,
    sync_error: Option<String>,
    vcard_extra: Option<String>,
    remote_raw: Option<String>,
    pending_op: String,
    conflict_kind: Option<String>,
    create_key: Option<String>,
    create_sent_at: Option<String>,
    create_payload: Option<String>,
    create_href: Option<String>,
    synced_at: Option<String>,
    created_at: String,
    updated_at: String,
}

const CARD_COLUMNS: &str = "id, account_id, provider, remote_id, etag, display_name, given_name, family_name, organization, job_title, birthday, notes, categories, contact_groups, sync_state, revision, base_json, conflict_json, sync_error, vcard_extra, remote_raw, pending_op, conflict_kind, create_key, create_sent_at, create_payload, create_href, synced_at, created_at, updated_at";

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
                groups: serde_json::from_str(&self.contact_groups).unwrap_or_default(),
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
            remote_raw: self.remote_raw,
            pending_op: self.pending_op,
            conflict_kind: self.conflict_kind,
            create_key: self.create_key,
            create_sent_at: self.create_sent_at,
            create_payload: self
                .create_payload
                .and_then(|json| serde_json::from_str(&json).ok()),
            create_href: self.create_href,
            synced_at: self.synced_at,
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

async fn load_children_range(
    conn: &mut SqliteConnection,
    first: &str,
    last: &str,
) -> Result<HashMap<String, Children>, sqlx::Error> {
    let mut out: HashMap<String, Children> = HashMap::new();
    for (card_id, value, kind, primary) in sqlx::query_as::<_, (String, String, Option<String>, i64)>(
        "SELECT card_id, email, kind, is_primary FROM contact_card_emails WHERE card_id BETWEEN ? AND ? ORDER BY card_id, position",
    )
    .bind(first)
    .bind(last)
    .fetch_all(&mut *conn)
    .await?
    {
        out.entry(card_id).or_default().emails.push(CardEmail { value, kind, primary: primary != 0 });
    }
    for (card_id, value, kind) in sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT card_id, phone, kind FROM contact_card_phones WHERE card_id BETWEEN ? AND ? ORDER BY card_id, position",
    )
    .bind(first)
    .bind(last)
    .fetch_all(&mut *conn)
    .await?
    {
        out.entry(card_id).or_default().phones.push(CardPhone { value, kind });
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
    for (card_id, kind, street, city, region, postal_code, country) in sqlx::query_as::<_, AddressRow>(
        "SELECT card_id, kind, street, city, region, postal_code, country FROM contact_card_addresses WHERE card_id BETWEEN ? AND ? ORDER BY card_id, position",
    )
    .bind(first)
    .bind(last)
    .fetch_all(&mut *conn)
    .await?
    {
        out.entry(card_id).or_default().addresses.push(CardAddress { kind, street, city, region, postal_code, country });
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

/// A delete waiting for the server hides the card; once the server refuses or
/// disagrees, it shows again so the user can act.
const VISIBLE: &str = "NOT (pending_op = 'delete' AND sync_state = 'pending')";

/// One page of cards after `after`, in id order, with their children. Visible
/// cards only unless `hidden` is set.
pub async fn page(
    pool: &SqlitePool,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<ContactCard>, CardError> {
    let mut conn = pool.acquire().await?;
    let rows = sqlx::query_as::<_, CardRow>(&format!(
        "SELECT {CARD_COLUMNS} FROM contact_cards WHERE id > ? AND {VISIBLE} ORDER BY id LIMIT ?"
    ))
    .bind(after.unwrap_or(""))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await?;
    let first = rows.first().map(|row| row.id.clone());
    let last = rows.last().map(|row| row.id.clone());
    let mut children = match (first, last) {
        (Some(first), Some(last)) => load_children_range(&mut conn, &first, &last).await?,
        _ => HashMap::new(),
    };
    Ok(rows
        .into_iter()
        .map(|row| {
            let kids = children.remove(&row.id).unwrap_or_default();
            row.into_card(kids)
        })
        .collect())
}

/// Every visible card, read a page at a time.
pub async fn list(pool: &SqlitePool) -> Result<Vec<ContactCard>, CardError> {
    let mut all = Vec::new();
    loop {
        let batch = page(
            pool,
            all.last().map(|card: &ContactCard| card.id.as_str()),
            CARD_PAGE,
        )
        .await?;
        let done = (batch.len() as i64) < CARD_PAGE;
        all.extend(batch);
        if done {
            break;
        }
    }
    all.sort_by_cached_key(|card| {
        card.fields
            .label()
            .or_else(|| card.fields.family_name.clone())
            .unwrap_or_default()
            .to_lowercase()
    });
    Ok(all)
}

/// Addresses of the contacts table that belong to no card, a page at a time.
pub async fn plain_contacts_page(
    pool: &SqlitePool,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<(String, Option<String>)>, CardError> {
    Ok(sqlx::query_as(
        "SELECT email, display_name FROM contacts WHERE card_id IS NULL AND email > ? ORDER BY email LIMIT ?",
    )
    .bind(after.unwrap_or(""))
    .bind(limit)
    .fetch_all(pool)
    .await?)
}

/// What a pull needs to know about each stored card of an account, without its children.
#[derive(Debug, Clone)]
pub struct Indexed {
    pub id: String,
    pub etag: Option<String>,
    pub sync_state: String,
    pub pending_op: String,
    pub revision: i64,
    pub synced_at: Option<String>,
    pub groups: Vec<String>,
}

pub async fn remote_index(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<HashMap<String, Indexed>, CardError> {
    let rows: Vec<(
        String,
        String,
        Option<String>,
        String,
        String,
        i64,
        Option<String>,
        String,
    )> = sqlx::query_as(
        "SELECT remote_id, id, etag, sync_state, pending_op, revision, synced_at, contact_groups FROM contact_cards
         WHERE account_id = ? AND remote_id IS NOT NULL",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(remote_id, id, etag, sync_state, pending_op, revision, synced_at, groups)| {
                (
                    remote_id,
                    Indexed {
                        id,
                        etag,
                        sync_state,
                        pending_op,
                        revision,
                        synced_at,
                        groups: serde_json::from_str(&groups).unwrap_or_default(),
                    },
                )
            },
        )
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
/// `known` are the addresses the card held before this write, `named` its name
/// then: a row still carrying it loses it with the card.
/// The row's personal note is the user's and is never written from a card.
async fn link_contacts(
    conn: &mut SqliteConnection,
    card_id: &str,
    fields: &CardFields,
    strict: bool,
    known: &[String],
    named: Option<&str>,
) -> Result<(), CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let label = fields.label();
    let mut linked = Vec::new();
    for email in &fields.emails {
        if let Some(owner) = find_by_email(conn, &email.value).await? {
            if owner != card_id {
                // An address this card already held stays; only a new one is checked.
                if strict && !known.contains(&email.value) {
                    return Err(CardError::EmailInUse(email.value.clone()));
                }
                continue;
            }
        }
        sqlx::query(
            "INSERT INTO contacts (id, email, display_name, frequency, created_at, updated_at, card_id)
             VALUES (?, ?, ?, 0, ?, ?, ?)
             ON CONFLICT(email) DO UPDATE SET
                display_name = CASE
                    WHEN excluded.display_name IS NOT NULL THEN excluded.display_name
                    WHEN contacts.card_id = excluded.card_id AND contacts.display_name = ? THEN NULL
                    ELSE contacts.display_name
                END,
                card_id = excluded.card_id,
                updated_at = excluded.updated_at",
        )
        .bind(format!("contact-{}", uuid::Uuid::new_v4()))
        .bind(&email.value)
        .bind(label.as_deref())
        .bind(&now)
        .bind(&now)
        .bind(card_id)
        .bind(named)
        .execute(&mut *conn)
        .await?;
        linked.push(email.value.clone());
    }
    release_rows(conn, card_id, &linked).await
}

/// Let go of the rows of `contacts` a card no longer lists. A surviving card
/// that lists the address takes the row over; one with mail history or a
/// personal note stays as a plain correspondent; any other goes with the card.
async fn release_rows(
    conn: &mut SqliteConnection,
    card_id: &str,
    keep: &[String],
) -> Result<(), CardError> {
    let keep = serde_json::to_string(keep).unwrap_or_else(|_| "[]".into());
    const SURVIVOR: &str = "SELECT e.card_id FROM contact_card_emails e
             JOIN contact_cards c ON c.id = e.card_id
             WHERE e.email = contacts.email AND e.card_id <> ?
               AND NOT (c.pending_op = 'delete' AND c.sync_state = 'pending')
             LIMIT 1";
    sqlx::query(&format!(
        "DELETE FROM contacts WHERE card_id = ? AND email NOT IN (SELECT value FROM json_each(?))
           AND frequency = 0 AND last_contacted IS NULL AND notes IS NULL
           AND NOT EXISTS ({})",
        SURVIVOR
    ))
    .bind(card_id)
    .bind(&keep)
    .bind(card_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(&format!(
        "UPDATE contacts SET card_id = ({SURVIVOR})
         WHERE card_id = ? AND email NOT IN (SELECT value FROM json_each(?))"
    ))
    .bind(card_id)
    .bind(card_id)
    .bind(&keep)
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
    pub raw: Option<&'a str>,
    /// The identity a create carries; set for a card that is not on the server yet.
    pub create_key: Option<&'a str>,
    pub strict: bool,
}

pub async fn insert(conn: &mut SqliteConnection, card: NewCard<'_>) -> Result<(), CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let fields = card.fields;
    let synced = card.sync_state == "synced";
    let base = synced.then(|| json_or_null(fields));
    sqlx::query(
        "INSERT INTO contact_cards
            (id, account_id, provider, remote_id, etag, display_name, given_name, family_name, organization,
             job_title, birthday, notes, categories, sync_state, revision, base_json, vcard_extra, remote_raw,
             create_key, synced_at, created_at, updated_at, contact_groups)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?)",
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
    .bind(card.raw)
    .bind(card.create_key)
    .bind(synced.then(|| now.clone()))
    .bind(&now)
    .bind(&now)
    .bind(json_or_null(&fields.groups))
    .execute(&mut *conn)
    .await?;
    replace_children(conn, card.id, fields).await?;
    link_contacts(conn, card.id, fields, card.strict, &[], None).await
}

async fn label_of(conn: &mut SqliteConnection, id: &str) -> Result<Option<String>, CardError> {
    Ok(get(conn, id).await?.and_then(|card| card.fields.label()))
}

/// The name the server gave what was just written (Google composes it). Only
/// on the revision that was sent, and without moving it: an open editor does
/// not take our own write for a change.
pub async fn set_server_names(
    conn: &mut SqliteConnection,
    id: &str,
    sent_revision: i64,
    names: &CardFields,
) -> Result<(), CardError> {
    let Some(card) = get(conn, id).await? else {
        return Ok(());
    };
    if card.revision != sent_revision || card.sync_state != "synced" {
        return Ok(());
    }
    let named = card.fields.label();
    let mut fields = card.fields;
    fields.display_name = names.display_name.clone();
    fields.given_name = names.given_name.clone();
    fields.family_name = names.family_name.clone();
    let updated = sqlx::query(
        "UPDATE contact_cards SET display_name = ?, given_name = ?, family_name = ?, base_json = ?
         WHERE id = ? AND revision = ? AND sync_state = 'synced'",
    )
    .bind(fields.display_name.as_deref())
    .bind(fields.given_name.as_deref())
    .bind(fields.family_name.as_deref())
    .bind(json_or_null(&fields))
    .bind(id)
    .bind(sent_revision)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    // A card that moved on keeps its own addresses and names.
    if updated == 0 {
        return Ok(());
    }
    link_contacts(conn, id, &fields, false, &[], named.as_deref()).await
}

/// A local edit: new fields, `revision + 1`, and the given sync state. An edit
/// of a card whose delete failed puts the card back.
pub async fn update_fields(
    conn: &mut SqliteConnection,
    id: &str,
    fields: &CardFields,
    sync_state: &str,
    strict: bool,
) -> Result<i64, CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let named = label_of(conn, id).await?;
    let known: Vec<String> =
        sqlx::query_scalar("SELECT email FROM contact_card_emails WHERE card_id = ?")
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
    let revision: Option<i64> = sqlx::query_scalar(
        "UPDATE contact_cards SET display_name = ?, given_name = ?, family_name = ?, organization = ?,
             job_title = ?, birthday = ?, notes = ?, categories = ?, sync_state = ?, sync_error = NULL,
             pending_op = 'upsert', conflict_kind = NULL, revision = revision + 1, updated_at = ?,
             contact_groups = ?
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
    .bind(json_or_null(&fields.groups))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let revision = revision.ok_or(CardError::NotFound)?;
    replace_children(conn, id, fields).await?;
    link_contacts(conn, id, fields, strict, &known, named.as_deref()).await?;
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
    raw: Option<&str>,
) -> Result<(), CardError> {
    apply_remote_where(conn, id, fields, etag, extra, raw, None).await?;
    Ok(())
}

/// A pull applies a listing only to a card that is still synced, unchanged
/// since it read it, and was last settled before the listing began.
pub struct PullGuard<'a> {
    pub revision: i64,
    pub listed_after: &'a str,
}

pub async fn apply_remote_where(
    conn: &mut SqliteConnection,
    id: &str,
    fields: &CardFields,
    etag: Option<&str>,
    extra: &[String],
    raw: Option<&str>,
    guard: Option<PullGuard<'_>>,
) -> Result<bool, CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let named = label_of(conn, id).await?;
    let (revision, listed_after) = match &guard {
        Some(guard) => (Some(guard.revision), Some(guard.listed_after)),
        None => (None, None),
    };
    let changed = sqlx::query(
        "UPDATE contact_cards SET display_name = ?, given_name = ?, family_name = ?, organization = ?,
             job_title = ?, birthday = ?, notes = ?, categories = ?, etag = ?, sync_state = 'synced',
             sync_error = NULL, conflict_json = NULL, conflict_kind = NULL, pending_op = 'upsert',
             base_json = ?, vcard_extra = ?, remote_raw = ?, synced_at = ?, updated_at = ?,
             revision = revision + 1, contact_groups = ?
         WHERE id = ?
           AND (? IS NULL OR (sync_state = 'synced' AND pending_op = 'upsert' AND revision = ?
                AND (synced_at IS NULL OR synced_at < ?)))",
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
    .bind(raw)
    .bind(&now)
    .bind(&now)
    .bind(json_or_null(&fields.groups))
    .bind(id)
    .bind(revision)
    .bind(revision)
    .bind(listed_after)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if changed == 0 {
        return if guard.is_some() {
            Ok(false)
        } else {
            Err(CardError::NotFound)
        };
    }
    replace_children(conn, id, fields).await?;
    link_contacts(conn, id, fields, false, &[], named.as_deref()).await?;
    Ok(true)
}

/// The write reached the server. Only the revision that was sent becomes
/// synced; a newer local edit stays pending. `started` is the card the request
/// was built from. Returns whether its revision matched.
pub async fn mark_synced(
    conn: &mut SqliteConnection,
    started: &ContactCard,
    remote_id: &str,
    etag: Option<&str>,
    raw: Option<&str>,
) -> Result<bool, CardError> {
    let now = chrono::Utc::now().to_rfc3339();
    let matched = sqlx::query(
        "UPDATE contact_cards SET sync_state = 'synced', sync_error = NULL, conflict_json = NULL,
             conflict_kind = NULL, remote_id = ?, etag = ?, base_json = ?, remote_raw = COALESCE(?, remote_raw),
             synced_at = ?
         WHERE id = ? AND revision = ? AND pending_op = 'upsert'",
    )
    .bind(remote_id)
    .bind(etag)
    .bind(json_or_null(&started.fields))
    .bind(raw)
    .bind(&now)
    .bind(&started.id)
    .bind(started.revision)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if matched {
        return Ok(true);
    }
    // Keep the new identity and etag so the next write is an update, unless a
    // pull or a settled conflict has since given the card another baseline.
    let untouched = get(conn, &started.id).await?.is_some_and(|card| {
        card.remote_id == started.remote_id
            && card.etag == started.etag
            && card.base == started.base
            && (started.create_key.is_none() || card.create_key == started.create_key)
    });
    if untouched {
        sqlx::query(
            "UPDATE contact_cards SET remote_id = ?, etag = ?, base_json = ?, remote_raw = COALESCE(?, remote_raw),
                 synced_at = ? WHERE id = ?",
        )
        .bind(remote_id)
        .bind(etag)
        .bind(json_or_null(&started.fields))
        .bind(raw)
        .bind(&now)
        .bind(&started.id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(false)
}

/// Park the card until the user chooses. `remote` is the server's version
/// (none when the server's copy is gone). Its etag, representation and extras
/// become what the choice works with; the base stays what the edit was made
/// on, so only the fields the user changed are sent.
pub async fn set_conflict(
    conn: &mut SqliteConnection,
    id: &str,
    kind: &str,
    remote: Option<&RemoteCard>,
) -> Result<(), CardError> {
    let extra = remote.filter(|card| !card.extra.is_empty());
    sqlx::query(
        "UPDATE contact_cards SET sync_state = 'conflict', conflict_kind = ?, conflict_json = ?,
             etag = COALESCE(?, etag), remote_raw = COALESCE(?, remote_raw),
             vcard_extra = CASE WHEN ? THEN ? ELSE vcard_extra END,
             sync_error = NULL WHERE id = ?",
    )
    .bind(kind)
    .bind(remote.map(|card| json_or_null(&card.fields)))
    .bind(remote.and_then(|card| card.etag.as_deref()))
    .bind(remote.and_then(|card| card.raw.as_deref()))
    .bind(remote.is_some())
    .bind(extra.map(|card| json_or_null(&card.extra)))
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
/// history or a personal note gave them a reason to, otherwise they go with it.
pub async fn delete(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    drop_rows(conn, id).await?;
    sqlx::query("DELETE FROM contact_cards WHERE id = ?")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn drop_rows(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    release_rows(conn, id, &[]).await
}

/// Hide the card until the server has deleted its copy. Its revision moves so a
/// create that is still in flight cannot mark it synced.
pub async fn mark_deleting(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    drop_rows(conn, id).await?;
    sqlx::query(
        "UPDATE contact_cards SET pending_op = 'delete', sync_state = 'pending', sync_error = NULL,
             conflict_json = NULL, conflict_kind = NULL, revision = revision + 1 WHERE id = ?",
    )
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
    sqlx::query("INSERT OR REPLACE INTO contact_card_tombstones (account_id, remote_id, created_at) VALUES (?, ?, ?)")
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

/// Remote ids a pull must not bring back, with when each delete was decided.
pub async fn tombstones(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<HashMap<String, String>, CardError> {
    Ok(sqlx::query_as::<_, (String, String)>(
        "SELECT remote_id, created_at FROM contact_card_tombstones WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect())
}

/// Forget the server identity: the next write creates the card again, as a
/// new create with an identity of its own.
pub async fn detach_remote(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET remote_id = NULL, etag = NULL, base_json = NULL, remote_raw = NULL,
             create_key = ?, create_sent_at = NULL, create_payload = NULL, create_href = NULL
         WHERE id = ?",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Claim the right to send a create: only while the card is still the revision
/// that was read, wanted and not yet claimed (`retry` allows a card whose
/// earlier attempt is already recorded). Records what is sent and where. A
/// card deleted or edited since the read is not claimed and nothing is sent.
pub async fn claim_create(
    conn: &mut SqliteConnection,
    id: &str,
    revision: i64,
    payload: &CardFields,
    href: Option<&str>,
    retry: bool,
) -> Result<bool, CardError> {
    let claimed = sqlx::query(
        "UPDATE contact_cards SET create_sent_at = ?, create_payload = ?, create_href = ?
         WHERE id = ? AND revision = ? AND pending_op = 'upsert'
           AND sync_state IN ('pending', 'failed') AND remote_id IS NULL
           AND (? OR create_sent_at IS NULL)",
    )
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(json_or_null(payload))
    .bind(href)
    .bind(id)
    .bind(revision)
    .bind(retry)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(claimed == 1)
}

/// The claimed create that carries `key`, if it has no server identity yet.
pub async fn find_pending_create(
    conn: &mut SqliteConnection,
    account_id: &str,
    key: &str,
) -> Result<Option<ContactCard>, CardError> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM contact_cards WHERE account_id = ? AND create_key = ?
           AND remote_id IS NULL AND create_payload IS NOT NULL",
    )
    .bind(account_id)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?;
    match id {
        Some(id) => get(conn, &id).await,
        None => Ok(None),
    }
}

/// What reconciling a card with the copy its create left on the server decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adopted {
    /// The server's copy is what was sent: carry on as an edit of it.
    Same,
    /// It is not: the card waits for the user to pick a side.
    Conflict,
}

/// Keeping the local version after a change on the server: the baseline is the
/// version the server holds now, so every field where this device differs is
/// sent, and the server's other edits to those fields are overwritten knowingly.
pub async fn rebase_on_conflict(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET base_json = conflict_json
         WHERE id = ? AND sync_state = 'conflict' AND conflict_kind = 'changed'
           AND pending_op = 'upsert' AND conflict_json IS NOT NULL",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Replace a card's memberships without it counting as an edit of its own.
pub async fn set_groups(
    conn: &mut SqliteConnection,
    id: &str,
    groups: &[String],
) -> Result<(), CardError> {
    sqlx::query("UPDATE contact_cards SET contact_groups = ? WHERE id = ?")
        .bind(json_or_null(&groups))
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The server refused the create outright, or the user asked for another try:
/// the next attempt may send. The payload stays, so an earlier attempt is
/// still looked for first.
pub async fn release_create(conn: &mut SqliteConnection, id: &str) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET create_sent_at = NULL WHERE id = ? AND remote_id IS NULL",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The server holds this card already (a create whose answer was lost, or a
/// pull that met it first). It is taken as the card's server identity, with
/// the payload that was sent as the base. A copy that differs from what was
/// sent is a conflict, never a merge.
pub async fn adopt_found(
    conn: &mut SqliteConnection,
    card: &ContactCard,
    found: &RemoteCard,
) -> Result<Adopted, CardError> {
    let sent = card
        .create_payload
        .clone()
        .unwrap_or_else(|| card.fields.clone());
    sqlx::query(
        "UPDATE contact_cards SET remote_id = ?, etag = ?, base_json = ?, remote_raw = ?,
             vcard_extra = COALESCE(?, vcard_extra) WHERE id = ?",
    )
    .bind(&found.remote_id)
    .bind(found.etag.as_deref())
    .bind(json_or_null(&sent))
    .bind(found.raw.as_deref())
    .bind((!found.extra.is_empty()).then(|| json_or_null(&found.extra)))
    .bind(&card.id)
    .execute(&mut *conn)
    .await?;
    if !crate::contact_cards::payload_matches(&sent, &found.fields) {
        // Someone edited the copy our create left: nothing is deleted or
        // overwritten on a guess, whatever this card was about to do.
        set_conflict(conn, &card.id, "changed", Some(found)).await?;
        // A create still in flight must not mark the card synced over the conflict.
        sqlx::query("UPDATE contact_cards SET revision = revision + 1 WHERE id = ?")
            .bind(&card.id)
            .execute(&mut *conn)
            .await?;
        return Ok(Adopted::Conflict);
    }
    if card.pending_op == "delete" {
        if let Some(account) = &card.account_id {
            add_tombstone(conn, account, &found.remote_id).await?;
        }
    } else if card.sync_state == "failed" && card.fields == sent {
        // An uncertain create the server did complete: nothing is left to send.
        sqlx::query(
            "UPDATE contact_cards SET sync_state = 'synced', sync_error = NULL, synced_at = ?
             WHERE id = ? AND sync_state = 'failed'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&card.id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(Adopted::Same)
}

/// Whether a delete decided here still keeps `remote_id` from coming back.
pub async fn has_tombstone(
    conn: &mut SqliteConnection,
    account_id: &str,
    remote_id: &str,
) -> Result<bool, CardError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM contact_card_tombstones WHERE account_id = ? AND remote_id = ?",
    )
    .bind(account_id)
    .bind(remote_id)
    .fetch_optional(&mut *conn)
    .await?
    .is_some())
}

/// Back to waiting for the queue, from `failed` (a retry) or from `conflict`
/// ("keep mine" only). Returns whether the card was still in that state.
pub async fn set_pending(
    conn: &mut SqliteConnection,
    id: &str,
    from: &str,
) -> Result<bool, CardError> {
    Ok(sqlx::query("UPDATE contact_cards SET sync_state = 'pending', sync_error = NULL, conflict_json = NULL, conflict_kind = NULL, revision = revision + 1 WHERE id = ? AND sync_state = ?")
        .bind(id)
        .bind(from)
        .execute(&mut *conn)
        .await?
        .rows_affected()
        == 1)
}

/// A local edit made on a base the server has moved on from: the card keeps
/// the edit and waits, with the version the edit was made on as the server's.
pub async fn park_changed(
    conn: &mut SqliteConnection,
    id: &str,
    server: &CardFields,
) -> Result<(), CardError> {
    sqlx::query(
        "UPDATE contact_cards SET sync_state = 'conflict', conflict_kind = 'changed', conflict_json = ?
         WHERE id = ?",
    )
    .bind(json_or_null(server))
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The server's copy is the one an edit was made on: the edit is sent against
/// the etag, representation and extras just read.
pub async fn set_remote_state(
    conn: &mut SqliteConnection,
    id: &str,
    etag: Option<&str>,
    extra: &[String],
    raw: Option<&str>,
) -> Result<(), CardError> {
    sqlx::query("UPDATE contact_cards SET etag = ?, vcard_extra = ?, remote_raw = COALESCE(?, remote_raw) WHERE id = ?")
        .bind(etag)
        .bind((!extra.is_empty()).then(|| json_or_null(&extra)))
        .bind(raw)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The state a write was decided on, for a check inside the transaction that settles it.
pub async fn revision_of(
    conn: &mut SqliteConnection,
    id: &str,
) -> Result<Option<(i64, String, String)>, CardError> {
    Ok(
        sqlx::query_as("SELECT revision, sync_state, pending_op FROM contact_cards WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// Delete a card the server no longer lists, but only if nothing touched it
/// since it was read: same revision, still synced, settled before the listing.
pub async fn delete_if_unchanged(
    conn: &mut SqliteConnection,
    id: &str,
    revision: i64,
    listed_after: &str,
) -> Result<bool, CardError> {
    let mut tx = sqlx::Connection::begin(&mut *conn).await?;
    let matched: Option<String> = sqlx::query_scalar(
        "SELECT id FROM contact_cards WHERE id = ? AND revision = ? AND sync_state = 'synced'
           AND pending_op = 'upsert' AND (synced_at IS NULL OR synced_at < ?)",
    )
    .bind(id)
    .bind(revision)
    .bind(listed_after)
    .fetch_optional(&mut *tx)
    .await?;
    if matched.is_none() {
        return Ok(false);
    }
    delete(&mut tx, id).await?;
    tx.commit().await?;
    Ok(true)
}
