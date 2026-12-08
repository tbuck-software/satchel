//! Saving, deleting and sending cards.
//!
//! A local change and its queue row commit in one transaction, so a crash
//! never leaves an edit that nothing will send. The queue row carries only the
//! card id: the executor sends whatever the card holds when it runs, so rapid
//! edits cost one request each at worst and never send stale content.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::merge::merge;
use super::remote::{
    GoogleClient, GraphClient, RemoteCard, RemoteError, Written, GOOGLE_PEOPLE_BASE, GRAPH_BASE,
};
use super::{CardFields, CardProvider};
use crate::db::contact_cards::{self as store, CardError, ContactCard, NewCard};
use crate::providers::dav::contacts::{carddav_config, CardDavClient};
use crate::providers::dav::DavConfig;
use crate::sync::errors::{SyncError, SyncResult};
use crate::sync::queue::{QueuedAction, SyncQueue};
use crate::utils::oauth::{
    access_token_from_account_config, fresh_account_config_for_provider, google_scope_granted,
    outlook_scope_granted, OAuthProvider, GOOGLE_CONTACTS_WRITE_SCOPE,
    OUTLOOK_CONTACTS_WRITE_SCOPE,
};

pub const ACTION_CONTACT_WRITE: &str = "contact_write";

/// Message keys that reach the user from a failed write.
pub const WRITE_PERMISSION_KEY: &str = "backend.errors.contactsWritePermissionRequired";
const ATTEMPTS: usize = 3;

#[derive(Debug, Clone)]
pub struct Endpoints {
    pub google: String,
    pub graph: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            google: GOOGLE_PEOPLE_BASE.into(),
            graph: GRAPH_BASE.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ContactWritePayload {
    Upsert {
        card_id: String,
    },
    /// The card is already gone locally, so the identity travels with the row.
    Delete {
        remote_id: String,
        etag: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct SaveCard {
    pub id: Option<String>,
    pub account_id: Option<String>,
    pub fields: CardFields,
}

/// Which provider holds an account's contacts, and whether the stored sign-in
/// may write them. Reads the stored config only; nothing here touches the network.
async fn account_target(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<(CardProvider, bool), CardError> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT provider, config FROM accounts WHERE id = ?")
            .bind(account_id)
            .fetch_optional(pool)
            .await?;
    let Some((provider, stored)) = row else {
        return Err(CardError::AccountUnsupported);
    };
    let config = crate::accounts::decrypt_account_config(account_id, &stored)
        .map_err(|_| CardError::AccountUnsupported)?;
    match provider.as_str() {
        "gmail" => Ok((
            CardProvider::Google,
            google_scope_granted(&config, GOOGLE_CONTACTS_WRITE_SCOPE) == Some(true),
        )),
        "outlook" => Ok((
            CardProvider::Graph,
            outlook_scope_granted(&config, OUTLOOK_CONTACTS_WRITE_SCOPE),
        )),
        _ if carddav_config(&config).is_some() => Ok((CardProvider::Carddav, true)),
        _ => Err(CardError::AccountUnsupported),
    }
}

fn queue_upsert(account_id: &str, card_id: &str) -> QueuedAction {
    QueuedAction::new(
        account_id.to_owned(),
        ACTION_CONTACT_WRITE,
        serde_json::to_value(ContactWritePayload::Upsert {
            card_id: card_id.to_owned(),
        })
        .unwrap_or_default(),
    )
}

pub async fn get_card(pool: &SqlitePool, id: &str) -> Result<ContactCard, CardError> {
    let mut conn = pool.acquire().await?;
    store::get(&mut conn, id).await?.ok_or(CardError::NotFound)
}

/// Create or edit a card. A provider-backed card is queued for write-back in
/// the same transaction; a local one stays on the device.
pub async fn save_card(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: SaveCard,
) -> Result<ContactCard, CardError> {
    let fields = input.fields.normalized();
    if fields.label().is_none() && fields.emails.is_empty() {
        return Err(CardError::Empty);
    }
    let existing = match &input.id {
        Some(id) => Some(get_card(pool, id).await?),
        None => None,
    };
    if existing
        .as_ref()
        .is_some_and(|card| card.sync_state == "conflict")
    {
        return Err(CardError::ConflictUnresolved);
    }
    let (account_id, provider) = match &existing {
        Some(card) => (
            card.account_id.clone(),
            CardProvider::parse(&card.provider).unwrap_or(CardProvider::Local),
        ),
        None => match input.account_id.as_deref() {
            Some(account) => (
                Some(account.to_owned()),
                account_target(pool, account).await?.0,
            ),
            None => (None, CardProvider::Local),
        },
    };
    if let (Some(account), true) = (&account_id, provider != CardProvider::Local) {
        if !account_target(pool, account).await?.1 {
            return Err(CardError::WritePermissionRequired);
        }
    }
    let local = provider == CardProvider::Local || account_id.is_none();
    let state = if local { "local" } else { "pending" };

    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let id = match existing {
        Some(card) => {
            store::update_fields(&mut tx, &card.id, &fields, state, true).await?;
            card.id
        }
        None => {
            let id = format!("card-{}", uuid::Uuid::new_v4());
            store::insert(
                &mut tx,
                NewCard {
                    id: &id,
                    account_id: account_id.as_deref(),
                    provider: provider.as_str(),
                    remote_id: None,
                    etag: None,
                    fields: &fields,
                    sync_state: state,
                    extra: &[],
                    strict: true,
                },
            )
            .await?;
            id
        }
    };
    if let (false, Some(account)) = (local, &account_id) {
        queue
            .enqueue_in_transaction(&mut tx, &queue_upsert(account, &id))
            .await
            .map_err(CardError::Queue)?;
    }
    tx.commit().await?;
    queue.wake_worker();
    get_card(pool, &id).await
}

/// Delete a card. A server copy is deleted by a queued request; until that has
/// run, a tombstone keeps the next pull from bringing the card back.
pub async fn delete_card(pool: &SqlitePool, queue: &SyncQueue, id: &str) -> Result<(), CardError> {
    let card = get_card(pool, id).await?;
    let remote = card.account_id.clone().zip(card.remote_id.clone());
    if let Some((account, _)) = &remote {
        if !account_target(pool, account).await?.1 {
            return Err(CardError::WritePermissionRequired);
        }
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    store::delete(&mut tx, id).await?;
    if let Some((account, remote_id)) = remote {
        store::add_tombstone(&mut tx, &account, &remote_id).await?;
        let payload = ContactWritePayload::Delete {
            remote_id,
            etag: card.etag.clone(),
        };
        queue
            .enqueue_in_transaction(
                &mut tx,
                &QueuedAction::new(
                    account,
                    ACTION_CONTACT_WRITE,
                    serde_json::to_value(payload).unwrap_or_default(),
                ),
            )
            .await
            .map_err(CardError::Queue)?;
    }
    tx.commit().await?;
    queue.wake_worker();
    Ok(())
}

/// Settle a conflict: keep the local version (sent against the server's
/// current etag) or take the server's.
pub async fn resolve_conflict(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    keep_local: bool,
) -> Result<ContactCard, CardError> {
    let card = get_card(pool, id).await?;
    let Some(remote) = card
        .conflict
        .clone()
        .filter(|_| card.sync_state == "conflict")
    else {
        return Ok(card);
    };
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if keep_local {
        store::set_pending(&mut tx, id).await?;
        if let Some(account) = &card.account_id {
            queue
                .enqueue_in_transaction(&mut tx, &queue_upsert(account, id))
                .await
                .map_err(CardError::Queue)?;
        }
    } else {
        store::apply_remote(
            &mut tx,
            id,
            &remote,
            card.etag.as_deref(),
            &card.vcard_extra,
        )
        .await?;
    }
    tx.commit().await?;
    queue.wake_worker();
    get_card(pool, id).await
}

/// Send a card whose write failed for good once more (after the user fixed the cause).
pub async fn retry_card(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
) -> Result<ContactCard, CardError> {
    let card = get_card(pool, id).await?;
    let Some(account) = card
        .account_id
        .clone()
        .filter(|_| card.sync_state == "failed")
    else {
        return Ok(card);
    };
    if !account_target(pool, &account).await?.1 {
        return Err(CardError::WritePermissionRequired);
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    store::set_pending(&mut tx, id).await?;
    queue
        .enqueue_in_transaction(&mut tx, &queue_upsert(&account, id))
        .await
        .map_err(CardError::Queue)?;
    tx.commit().await?;
    queue.wake_worker();
    get_card(pool, id).await
}

// ------------------------------------------------------------- executing --

/// An authenticated route to one account's address book.
pub enum Session {
    Google { token: String, base: String },
    Graph { token: String, base: String },
    Dav { config: DavConfig },
}

impl Session {
    pub async fn open(
        pool: &SqlitePool,
        account_id: &str,
        endpoints: &Endpoints,
    ) -> SyncResult<Self> {
        let provider: Option<String> =
            sqlx::query_scalar("SELECT provider FROM accounts WHERE id = ?")
                .bind(account_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| SyncError::Transient(error.to_string()))?;
        let denied = || SyncError::Permanent(WRITE_PERMISSION_KEY.into());
        match provider.as_deref() {
            Some("gmail") => {
                let config =
                    fresh_account_config_for_provider(pool, account_id, OAuthProvider::Gmail)
                        .await?;
                if google_scope_granted(&config, GOOGLE_CONTACTS_WRITE_SCOPE) != Some(true) {
                    return Err(denied());
                }
                let token = access_token_from_account_config(OAuthProvider::Gmail, &config).await?;
                Ok(Self::Google {
                    token,
                    base: endpoints.google.clone(),
                })
            }
            Some("outlook") => {
                let config =
                    fresh_account_config_for_provider(pool, account_id, OAuthProvider::Outlook)
                        .await?;
                if !outlook_scope_granted(&config, OUTLOOK_CONTACTS_WRITE_SCOPE) {
                    return Err(denied());
                }
                let token =
                    access_token_from_account_config(OAuthProvider::Outlook, &config).await?;
                Ok(Self::Graph {
                    token,
                    base: endpoints.graph.clone(),
                })
            }
            Some(_) => {
                let stored: String = sqlx::query_scalar("SELECT config FROM accounts WHERE id = ?")
                    .bind(account_id)
                    .fetch_one(pool)
                    .await
                    .map_err(|error| SyncError::Transient(error.to_string()))?;
                let config = crate::accounts::decrypt_account_config(account_id, &stored)
                    .map_err(SyncError::Permanent)?;
                carddav_config(&config)
                    .map(|config| Self::Dav { config })
                    .ok_or_else(|| {
                        SyncError::Permanent("backend.errors.contactAccountUnsupported".into())
                    })
            }
            None => Err(SyncError::Permanent(
                "backend.errors.accountNotFound".into(),
            )),
        }
    }

    async fn create(
        &self,
        client: &reqwest::Client,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .create(fields)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .create(fields)
                .await
            }
            Self::Dav { config } => {
                let dav = CardDavClient { client, config };
                let book = dav.writable_book().await?;
                dav.create(&book, fields).await
            }
        }
    }

    async fn update(
        &self,
        client: &reqwest::Client,
        card: &ContactCard,
        remote_id: &str,
        fields: &CardFields,
    ) -> Result<Written, RemoteError> {
        let etag = card.etag.as_deref();
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .update(remote_id, etag, fields)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .update(remote_id, etag, fields)
                .await
            }
            Self::Dav { config } => {
                CardDavClient { client, config }
                    .update(remote_id, etag, fields, &card.vcard_extra)
                    .await
            }
        }
    }

    async fn get(
        &self,
        client: &reqwest::Client,
        remote_id: &str,
    ) -> Result<RemoteCard, RemoteError> {
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .get(remote_id)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .get(remote_id)
                .await
            }
            Self::Dav { config } => CardDavClient { client, config }.get(remote_id).await,
        }
    }

    async fn delete(
        &self,
        client: &reqwest::Client,
        remote_id: &str,
        etag: Option<&str>,
    ) -> Result<(), RemoteError> {
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .delete(remote_id)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .delete(remote_id)
                .await
            }
            Self::Dav { config } => {
                CardDavClient { client, config }
                    .delete(remote_id, etag)
                    .await
            }
        }
    }
}

fn card_error(error: CardError) -> SyncError {
    SyncError::Transient(error.to_string())
}

/// What the queue does with a failed request: wait, retry, or give up.
fn sync_error(error: RemoteError) -> SyncError {
    match error {
        RemoteError::Conflict => SyncError::Transient("contact changed on the server".into()),
        RemoteError::NotFound => SyncError::Permanent("backend.errors.contactNotFound".into()),
        RemoteError::Forbidden => SyncError::Permanent(WRITE_PERMISSION_KEY.into()),
        RemoteError::RateLimited(after) => {
            SyncError::rate_limited("contact request rate limited", after)
        }
        RemoteError::Permanent(message) => SyncError::Permanent(message),
        RemoteError::Transient(message) => SyncError::Transient(message),
    }
}

/// Run one queued contact write.
pub async fn execute_contact_write(
    pool: &SqlitePool,
    endpoints: &Endpoints,
    action: &QueuedAction,
) -> SyncResult<()> {
    let payload: ContactWritePayload = serde_json::from_value(action.payload.clone())
        .map_err(|error| SyncError::Permanent(format!("unreadable contact write: {error}")))?;
    // A card deleted or settled before its row ran needs no session at all.
    if let ContactWritePayload::Upsert { card_id } = &payload {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|error| SyncError::Transient(error.to_string()))?;
        let card = store::get(&mut conn, card_id).await.map_err(card_error)?;
        if !card.is_some_and(|card| matches!(card.sync_state.as_str(), "pending" | "failed")) {
            return Ok(());
        }
    }
    let session = Session::open(pool, &action.account_id, endpoints).await?;
    let client = crate::utils::http::client();
    run_write(pool, &session, &client, &action.account_id, payload).await
}

pub async fn run_write(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    account_id: &str,
    payload: ContactWritePayload,
) -> SyncResult<()> {
    match payload {
        ContactWritePayload::Delete { remote_id, etag } => {
            session
                .delete(client, &remote_id, etag.as_deref())
                .await
                .or_else(|error| {
                    if error == RemoteError::NotFound {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })
                .map_err(sync_error)?;
            let mut conn = pool
                .acquire()
                .await
                .map_err(|error| SyncError::Transient(error.to_string()))?;
            store::remove_tombstone(&mut conn, account_id, &remote_id)
                .await
                .map_err(card_error)
        }
        ContactWritePayload::Upsert { card_id } => {
            run_upsert(pool, session, client, &card_id).await
        }
    }
}

async fn run_upsert(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card_id: &str,
) -> SyncResult<()> {
    for _ in 0..ATTEMPTS {
        let mut conn = pool
            .acquire()
            .await
            .map_err(|error| SyncError::Transient(error.to_string()))?;
        let Some(card) = store::get(&mut conn, card_id).await.map_err(card_error)? else {
            return Ok(());
        };
        if !matches!(card.sync_state.as_str(), "pending" | "failed") {
            return Ok(());
        }
        let sent = card.fields.clone();
        let result = match card.remote_id.clone() {
            None => session.create(client, &sent).await,
            Some(remote_id) => session.update(client, &card, &remote_id, &sent).await,
        };
        match result {
            Ok(written) => {
                store::mark_synced(
                    &mut conn,
                    card_id,
                    card.revision,
                    &written.remote_id,
                    written.etag.as_deref(),
                    &sent,
                    &card.vcard_extra,
                )
                .await
                .map_err(card_error)?;
                return Ok(());
            }
            Err(RemoteError::Conflict) => {
                let Some(remote_id) = card.remote_id.clone() else {
                    return Err(sync_error(RemoteError::Conflict));
                };
                match session.get(client, &remote_id).await {
                    Ok(remote) => {
                        let base = card.base.clone().unwrap_or_default();
                        let outcome = merge(&base, &sent, &remote.fields);
                        if outcome.conflicts.is_empty() {
                            let mut tx = sqlx::Connection::begin(&mut *conn)
                                .await
                                .map_err(|error| SyncError::Transient(error.to_string()))?;
                            store::rebase(
                                &mut tx,
                                card_id,
                                &remote.fields,
                                remote.etag.as_deref(),
                                &remote.extra,
                            )
                            .await
                            .map_err(card_error)?;
                            store::update_fields(
                                &mut tx,
                                card_id,
                                &outcome.merged,
                                "pending",
                                false,
                            )
                            .await
                            .map_err(card_error)?;
                            tx.commit()
                                .await
                                .map_err(|error| SyncError::Transient(error.to_string()))?;
                        } else {
                            store::rebase(
                                &mut conn,
                                card_id,
                                &remote.fields,
                                remote.etag.as_deref(),
                                &remote.extra,
                            )
                            .await
                            .map_err(card_error)?;
                            store::set_conflict(
                                &mut conn,
                                card_id,
                                &remote.fields,
                                remote.etag.as_deref(),
                            )
                            .await
                            .map_err(card_error)?;
                            return Ok(());
                        }
                    }
                    // The server copy is gone: the edit stands, as a new card.
                    Err(RemoteError::NotFound) => {
                        store::detach_remote(&mut conn, card_id)
                            .await
                            .map_err(card_error)?;
                    }
                    Err(error) => return Err(sync_error(error)),
                }
            }
            Err(RemoteError::NotFound) if card.remote_id.is_some() => {
                store::detach_remote(&mut conn, card_id)
                    .await
                    .map_err(card_error)?;
            }
            Err(error) => {
                let error = sync_error(error);
                if let SyncError::Permanent(message) = &error {
                    let key = if message.starts_with("backend.errors.") {
                        message.as_str()
                    } else {
                        "backend.errors.contactWriteFailed"
                    };
                    store::set_failed(&mut conn, card_id, key)
                        .await
                        .map_err(card_error)?;
                }
                return Err(error);
            }
        }
    }
    Err(SyncError::Transient(
        "contact kept changing on the server".into(),
    ))
}

/// An account that can hold contacts, and whether this device may write them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactDestination {
    pub account_id: String,
    pub email: String,
    pub provider: CardProvider,
    pub can_write: bool,
}

pub async fn contact_destinations(pool: &SqlitePool) -> Result<Vec<ContactDestination>, CardError> {
    let accounts: Vec<(String, String)> =
        sqlx::query_as("SELECT id, email FROM accounts WHERE is_active = 1 ORDER BY created_at")
            .fetch_all(pool)
            .await?;
    let mut out = Vec::new();
    for (account_id, email) in accounts {
        if let Ok((provider, can_write)) = account_target(pool, &account_id).await {
            out.push(ContactDestination {
                account_id,
                email,
                provider,
                can_write,
            });
        }
    }
    Ok(out)
}
