//! Saving, deleting and sending cards.
//!
//! A local change and its queue row commit in one transaction, so a crash
//! never leaves an edit that nothing will send. The queue row carries only the
//! card id: the executor sends whatever the card holds when it runs.
//!
//! Nothing is merged. An edit is sent against the etag of the base it was made
//! on; when the server's copy moved on, the card waits for the user to pick a
//! side.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::remote::{
    google_person_to_card, GoogleClient, GraphClient, RemoteCard, RemoteError, Written,
    GOOGLE_PEOPLE_BASE, GRAPH_BASE,
};
use super::{validate_for_provider, CardFields, CardProvider};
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
/// The create's outcome is unknown; retrying may make a second card. Shown with Retry.
pub const CREATE_UNCERTAIN_KEY: &str = "backend.errors.contactCreateUncertain";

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
    /// The card stays, hidden, until the server has deleted its copy.
    Delete {
        card_id: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SaveCard {
    pub id: Option<String>,
    pub account_id: Option<String>,
    pub fields: CardFields,
    /// Import only: the file's UID, kept by a card that stays on this device.
    pub uid: Option<String>,
    /// Import only: properties the model does not carry, kept for export.
    pub extra: Vec<String>,
    /// An edit: what the editor opened on.
    pub base: Option<SaveBase>,
    /// An edit: the groups the user changed. The others keep what the card
    /// holds now, so a stale form cannot overwrite what it never touched.
    pub changed: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveBase {
    /// Moves with a pull or a local edit, but not when a queued write settles.
    pub revision: i64,
    /// Moves when a write settles, ours included.
    pub etag: Option<String>,
}

/// `current` with the named groups taken from `edited`.
fn apply_changes(current: &CardFields, edited: &CardFields, changed: &[String]) -> CardFields {
    let mut out = current.clone();
    for name in changed {
        match name.as_str() {
            "display_name" => out.display_name = edited.display_name.clone(),
            "given_name" => out.given_name = edited.given_name.clone(),
            "family_name" => out.family_name = edited.family_name.clone(),
            "organization" => out.organization = edited.organization.clone(),
            "job_title" => out.job_title = edited.job_title.clone(),
            "birthday" => out.birthday = edited.birthday.clone(),
            "notes" => out.notes = edited.notes.clone(),
            "emails" => out.emails = edited.emails.clone(),
            "phones" => out.phones = edited.phones.clone(),
            "addresses" => out.addresses = edited.addresses.clone(),
            "categories" => out.categories = edited.categories.clone(),
            "groups" => out.groups = edited.groups.clone(),
            _ => {}
        }
    }
    out.normalized()
}

/// A display name that only joined the name parts follows them when they are
/// renamed; one chosen on its own stays.
fn follow_name_parts(before: &CardFields, after: &mut CardFields) {
    let parts = |fields: &CardFields| (fields.given_name.clone(), fields.family_name.clone());
    if before.display_name != after.display_name || parts(before) == parts(after) {
        return;
    }
    let joined = |fields: &CardFields| {
        CardFields {
            display_name: None,
            ..fields.clone()
        }
        .label()
    };
    if before.display_name.is_some() && before.display_name == joined(before) {
        after.display_name = joined(after);
    }
}

/// Only Google cards have groups. The user chooses among the account's own
/// groups; Google's (and any not listed yet) stay as the card holds them. A
/// group deleted while the form was open is dropped.
async fn keep_known_groups(
    conn: &mut sqlx::SqliteConnection,
    google_account: Option<&str>,
    current: Option<&ContactCard>,
    fields: &mut CardFields,
) -> Result<(), CardError> {
    let Some(account) = google_account else {
        fields.groups.clear();
        return Ok(());
    };
    let known = known_groups(conn, account).await?;
    let held = current.map(|card| card.fields.groups.clone());
    let held = held.unwrap_or_default();
    let adds_system = fields
        .groups
        .iter()
        .any(|group| !held.contains(group) && known.get(group).is_some_and(|system| *system));
    if adds_system {
        return Err(CardError::Group(super::groups::READ_ONLY_KEY));
    }
    fields.groups = groups_of(&known, &fields.groups, &held);
    Ok(())
}

/// The account's groups and whether each is Google's own.
async fn known_groups(
    conn: &mut sqlx::SqliteConnection,
    account: &str,
) -> Result<std::collections::HashMap<String, bool>, CardError> {
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT resource_name, is_system FROM contact_groups WHERE account_id = ?")
            .bind(account)
            .fetch_all(conn)
            .await?;
    Ok(rows.into_iter().collect())
}

/// The user's own groups as `chosen` has them, every other one as `held` has.
fn groups_of(
    known: &std::collections::HashMap<String, bool>,
    chosen: &[String],
    held: &[String],
) -> Vec<String> {
    let own = |group: &&String| known.get(*group) == Some(&false);
    let mut out: Vec<String> = chosen.iter().filter(own).cloned().collect();
    out.extend(held.iter().filter(|group| !own(group)).cloned());
    out.sort();
    out.dedup();
    out
}

/// Fails with the consent error when the account's sign-in may not write contacts.
pub async fn require_write(pool: &SqlitePool, account_id: &str) -> Result<(), CardError> {
    let (provider, writable) = account_target(pool, account_id).await?;
    if provider != CardProvider::Local && !writable {
        return Err(CardError::WritePermissionRequired);
    }
    Ok(())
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

fn queue_action(account_id: &str, payload: ContactWritePayload) -> QueuedAction {
    QueuedAction::new(
        account_id.to_owned(),
        ACTION_CONTACT_WRITE,
        serde_json::to_value(payload).unwrap_or_default(),
    )
}

fn queue_upsert(account_id: &str, card_id: &str) -> QueuedAction {
    queue_action(
        account_id,
        ContactWritePayload::Upsert {
            card_id: card_id.to_owned(),
        },
    )
}

pub async fn get_card(pool: &SqlitePool, id: &str) -> Result<ContactCard, CardError> {
    let mut conn = pool.acquire().await?;
    store::get(&mut conn, id).await?.ok_or(CardError::NotFound)
}

/// Failed rows of a card's earlier writes are replaced by the new one, not left
/// next to it to be retried by themselves.
async fn retire_failed_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    card_id: &str,
) -> Result<(), CardError> {
    sqlx::query(
        "DELETE FROM sync_queue WHERE action_type = ? AND status = 'failed'
           AND json_extract(payload, '$.card_id') = ?",
    )
    .bind(ACTION_CONTACT_WRITE)
    .bind(card_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Create or edit a card. A provider-backed card is queued for write-back in
/// the same transaction; a local one stays on the device. An edit made on a
/// base the card has moved on from (a pull, a settled write) is not sent: it
/// parks the card as "changed on the server" and the user picks a side.
pub async fn save_card(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: SaveCard,
) -> Result<ContactCard, CardError> {
    let incoming = input.fields.normalized();
    let (account_id, provider) = match &input.id {
        Some(id) => {
            let card = get_card(pool, id).await?;
            (
                card.account_id.clone(),
                CardProvider::parse(&card.provider).unwrap_or(CardProvider::Local),
            )
        }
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
    let current = match &input.id {
        Some(id) => Some(store::get(&mut tx, id).await?.ok_or(CardError::NotFound)?),
        None => None,
    };
    if let Some(card) = &current {
        if card.sync_state == "conflict" {
            return Err(CardError::ConflictUnresolved);
        }
        // A card whose delete is on its way is hidden; there is nothing to edit.
        if card.pending_op == "delete" && card.sync_state == "pending" {
            return Err(CardError::NotFound);
        }
    }
    let mut fields = match (&current, &input.changed) {
        (Some(card), Some(changed)) => apply_changes(&card.fields, &incoming, changed),
        _ => incoming,
    };
    if let Some(card) = &current {
        follow_name_parts(&card.fields, &mut fields);
    }
    keep_known_groups(
        &mut tx,
        (provider == CardProvider::Google)
            .then_some(account_id.as_deref())
            .flatten(),
        current.as_ref(),
        &mut fields,
    )
    .await?;
    if fields.label().is_none() && fields.emails.is_empty() {
        return Err(CardError::Empty);
    }
    validate_for_provider(provider, &fields).map_err(CardError::ProviderLimit)?;

    let stale = match (&current, &input.base) {
        (Some(card), Some(base)) => base.revision != card.revision || base.etag != card.etag,
        _ => false,
    };
    let id = match current {
        // A synced card the server's state moved under: the edit is kept apart.
        Some(card)
            if stale && !local && card.remote_id.is_some() && card.sync_state == "synced" =>
        {
            let server = card.base.clone().unwrap_or_else(|| card.fields.clone());
            store::update_fields(&mut tx, &card.id, &fields, "conflict", true).await?;
            store::park_changed(&mut tx, &card.id, &server).await?;
            retire_failed_rows(&mut tx, &card.id).await?;
            tx.commit().await?;
            return get_card(pool, &card.id).await;
        }
        // Anything else saved since is this device's own version: a form opened
        // on an older one must not replace it.
        Some(_) if stale => return Err(CardError::Stale),
        Some(card) => {
            store::update_fields(&mut tx, &card.id, &fields, state, true).await?;
            retire_failed_rows(&mut tx, &card.id).await?;
            card.id
        }
        None => {
            let id = format!("card-{}", uuid::Uuid::new_v4());
            let key = uuid::Uuid::new_v4().to_string();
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
                    extra: &input.extra,
                    raw: None,
                    create_key: if local {
                        input.uid.as_deref()
                    } else {
                        Some(key.as_str())
                    },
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

/// Delete a card. A server copy is deleted by a queued request, and the card
/// stays hidden until that has run, so a failed or contested delete can still
/// be answered. A tombstone keeps the next pull from bringing it back.
pub async fn delete_card(pool: &SqlitePool, queue: &SyncQueue, id: &str) -> Result<(), CardError> {
    let account = get_card(pool, id).await?.account_id;
    let permitted = match &account {
        Some(account) => Some(account_target(pool, account).await.map(|target| target.1)),
        None => None,
    };
    // Decided in one write transaction: a create that was claimed since is on
    // its way to the server and needs a remote delete; one not claimed cannot
    // be claimed once the row is gone.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let card = store::get(&mut tx, id).await?.ok_or(CardError::NotFound)?;
    let on_server = card.remote_id.is_some() || card.create_payload.is_some();
    let Some(account) = card.account_id.clone().filter(|_| on_server) else {
        store::delete(&mut tx, id).await?;
        tx.commit().await?;
        return Ok(());
    };
    match permitted {
        Some(Ok(true)) => {}
        Some(Ok(false)) | None => return Err(CardError::WritePermissionRequired),
        Some(Err(error)) => return Err(error),
    }
    store::mark_deleting(&mut tx, id).await?;
    if let Some(remote_id) = &card.remote_id {
        store::add_tombstone(&mut tx, &account, remote_id).await?;
    }
    retire_failed_rows(&mut tx, id).await?;
    queue
        .enqueue_in_transaction(
            &mut tx,
            &queue_action(
                &account,
                ContactWritePayload::Delete {
                    card_id: id.to_owned(),
                },
            ),
        )
        .await
        .map_err(CardError::Queue)?;
    tx.commit().await?;
    queue.wake_worker();
    Ok(())
}

/// Settle a conflict. `keep_local` keeps this device's version (an edit is
/// sent again, a delete is carried out, a deleted card is created anew);
/// otherwise the server's stands (its copy is taken, the card is restored, or
/// the deletion is accepted). The card is read and settled in one write
/// transaction; a view of an older revision settles nothing.
pub async fn resolve_conflict(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    keep_local: bool,
    seen_revision: Option<i64>,
) -> Result<ContactCard, CardError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let card = store::get(&mut tx, id).await?.ok_or(CardError::NotFound)?;
    if card.sync_state != "conflict" || seen_revision.is_some_and(|seen| seen != card.revision) {
        return Ok(card);
    }
    let deleting = card.pending_op == "delete";
    let server_gone = card.conflict_kind.as_deref() == Some("deleted");
    match (keep_local, server_gone) {
        // The server dropped the card and the user's edit (or delete) stands.
        (true, true) if deleting => store::delete(&mut tx, id).await?,
        (true, true) => {
            store::detach_remote(&mut tx, id).await?;
            // A new contact takes the user's own groups only.
            if let Some(account) = &card.account_id {
                let known = known_groups(&mut tx, account).await?;
                let groups = groups_of(&known, &card.fields.groups, &[]);
                store::set_groups(&mut tx, id, &groups).await?;
            }
            store::set_pending(&mut tx, id, "conflict").await?;
            enqueue_for(
                queue,
                &mut tx,
                &card,
                ContactWritePayload::Upsert { card_id: id.into() },
            )
            .await?;
        }
        // The server dropped the card and so is the user's wish: accept it.
        (false, true) => store::delete(&mut tx, id).await?,
        (true, false) => {
            if deleting {
                if let (Some(account), Some(remote_id)) = (&card.account_id, &card.remote_id) {
                    store::add_tombstone(&mut tx, account, remote_id).await?;
                }
            } else {
                store::rebase_on_conflict(&mut tx, id).await?;
                if let (Some(account), Some(server)) = (&card.account_id, &card.conflict) {
                    let known = known_groups(&mut tx, account).await?;
                    let groups = groups_of(&known, &card.fields.groups, &server.groups);
                    store::set_groups(&mut tx, id, &groups).await?;
                }
            }
            store::set_pending(&mut tx, id, "conflict").await?;
            let payload = if deleting {
                ContactWritePayload::Delete { card_id: id.into() }
            } else {
                ContactWritePayload::Upsert { card_id: id.into() }
            };
            enqueue_for(queue, &mut tx, &card, payload).await?;
        }
        (false, false) => {
            let remote = card.conflict.clone().unwrap_or_else(|| card.fields.clone());
            store::apply_remote(
                &mut tx,
                id,
                &remote,
                card.etag.as_deref(),
                &card.vcard_extra,
                card.remote_raw.as_deref(),
            )
            .await?;
            if let (true, Some(account), Some(remote_id)) =
                (deleting, &card.account_id, &card.remote_id)
            {
                store::remove_tombstone(&mut tx, account, remote_id).await?;
            }
        }
    }
    tx.commit().await?;
    queue.wake_worker();
    match get_card(pool, id).await {
        Ok(card) => Ok(card),
        // Accepting the server's deletion removes the card; hand back what it was.
        Err(CardError::NotFound) => Ok(card),
        Err(error) => Err(error),
    }
}

async fn enqueue_for(
    queue: &SyncQueue,
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    card: &ContactCard,
    payload: ContactWritePayload,
) -> Result<(), CardError> {
    if let Some(account) = &card.account_id {
        retire_failed_rows(tx, &card.id).await?;
        queue
            .enqueue_in_transaction(tx, &queue_action(account, payload))
            .await
            .map_err(CardError::Queue)?;
    }
    Ok(())
}

/// Send a card whose write failed for good once more (after the user fixed
/// the cause). The row that failed runs again, and the card goes back to
/// pending, in one transaction; only when no such row is left is a new one made.
pub async fn retry_card(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
) -> Result<ContactCard, CardError> {
    let card = get_card(pool, id).await?;
    retry_inspected(pool, queue, card).await
}

/// `retry_card` for the failure in `card`, and nothing the card became since.
pub(super) async fn retry_inspected(
    pool: &SqlitePool,
    queue: &SyncQueue,
    card: ContactCard,
) -> Result<ContactCard, CardError> {
    let id = card.id.as_str();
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
    let unchanged = store::get(&mut tx, id).await?.is_some_and(|now| {
        now.sync_state == "failed"
            && now.revision == card.revision
            && now.pending_op == card.pending_op
    });
    if !unchanged || !store::set_pending(&mut tx, id, "failed").await? {
        // Settled by something else meanwhile.
        drop(tx);
        return get_card(pool, id).await;
    }
    // The user chose to send again, knowing an earlier attempt may have arrived.
    if card.remote_id.is_none() && card.pending_op == "upsert" {
        store::release_create(&mut tx, id).await?;
    }
    let failed: Option<String> = sqlx::query_scalar(
        "SELECT id FROM sync_queue WHERE action_type = ? AND status = 'failed'
           AND json_extract(payload, '$.card_id') = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(ACTION_CONTACT_WRITE)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let requeued = match &failed {
        Some(row) => queue
            .requeue_failed_in_transaction(&mut tx, row)
            .await
            .map_err(CardError::Queue)?,
        None => false,
    };
    if !requeued {
        let payload = if card.pending_op == "delete" {
            ContactWritePayload::Delete { card_id: id.into() }
        } else {
            ContactWritePayload::Upsert { card_id: id.into() }
        };
        queue
            .enqueue_in_transaction(&mut tx, &queue_action(&account, payload))
            .await
            .map_err(CardError::Queue)?;
    }
    tx.commit().await?;
    queue.wake_worker();
    get_card(pool, id).await
}

/// The queue gave up on a write: the card says so, instead of staying pending
/// behind a row that will never run again.
pub async fn on_action_failed(pool: &SqlitePool, action: &QueuedAction, error: &str) {
    let Ok(payload) = serde_json::from_value::<ContactWritePayload>(action.payload.clone()) else {
        return;
    };
    let (ContactWritePayload::Upsert { card_id } | ContactWritePayload::Delete { card_id }) =
        payload;
    let key = if error.starts_with("backend.errors.") {
        error
    } else {
        "backend.errors.contactWriteFailed"
    };
    if let Ok(mut conn) = pool.acquire().await {
        if let Err(cause) = store::set_failed(&mut conn, &card_id, key).await {
            tracing::warn!(error = ?cause, "contact card failure could not be recorded");
        }
    }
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
                    .map_err(SyncError::credential_failure)?;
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

    /// Where a CardDAV create goes: the collection recorded for this card, else
    /// the account's writable book. Other providers have no collection.
    async fn target(
        &self,
        client: &reqwest::Client,
        recorded: Option<&str>,
    ) -> Result<Option<String>, RemoteError> {
        match self {
            Self::Dav { config } => match recorded {
                Some(href) => Ok(Some(href.to_owned())),
                None => Ok(Some(
                    CardDavClient { client, config }
                        .writable_book()
                        .await?
                        .to_string(),
                )),
            },
            _ => Ok(None),
        }
    }

    async fn create(
        &self,
        client: &reqwest::Client,
        fields: &CardFields,
        key: &str,
        href: Option<&str>,
    ) -> Result<Written, RemoteError> {
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .create(fields, key)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .create(fields, key)
                .await
            }
            Self::Dav { config } => {
                let dav = CardDavClient { client, config };
                let book = book_url(href)?;
                dav.create(&book, fields, key).await
            }
        }
    }

    /// The card an earlier create left on the server, if its answer was lost.
    async fn find_created(
        &self,
        client: &reqwest::Client,
        key: &str,
        href: Option<&str>,
    ) -> Result<Option<RemoteCard>, RemoteError> {
        match self {
            Self::Google { token, base } => {
                GoogleClient {
                    client,
                    token,
                    base,
                }
                .find_created(key)
                .await
            }
            Self::Graph { token, base } => {
                GraphClient {
                    client,
                    token,
                    base,
                }
                .find_created(key)
                .await
            }
            Self::Dav { config } => {
                let dav = CardDavClient { client, config };
                let book = match href {
                    Some(_) => book_url(href)?,
                    None => dav.writable_book().await?,
                };
                dav.find_created(&book, key).await
            }
        }
    }

    async fn update(
        &self,
        client: &reqwest::Client,
        card: &ContactCard,
        remote_id: &str,
        etag: &str,
        raw: &str,
        base: &CardFields,
    ) -> Result<Written, RemoteError> {
        let fields = &card.fields;
        match self {
            Self::Google { token, base: url } => {
                GoogleClient {
                    client,
                    token,
                    base: url,
                }
                .update(remote_id, Some(etag), raw, base, fields)
                .await
            }
            Self::Graph { token, base: url } => {
                GraphClient {
                    client,
                    token,
                    base: url,
                }
                .update(remote_id, Some(etag), raw, base, fields)
                .await
            }
            Self::Dav { config } => {
                CardDavClient { client, config }
                    .update(remote_id, Some(etag), raw, base, fields, &card.vcard_extra)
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
                .delete(remote_id, etag)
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

fn book_url(href: Option<&str>) -> Result<reqwest::Url, RemoteError> {
    href.and_then(|href| reqwest::Url::parse(href).ok())
        .ok_or_else(|| RemoteError::Permanent("backend.errors.contactAddressBookReadOnly".into()))
}

fn card_error(error: CardError) -> SyncError {
    SyncError::Transient(error.to_string())
}

fn db_error(error: sqlx::Error) -> SyncError {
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
    let card_id = match &payload {
        ContactWritePayload::Upsert { card_id } | ContactWritePayload::Delete { card_id } => {
            card_id
        }
    };
    let mut conn = pool.acquire().await.map_err(db_error)?;
    let card = store::get(&mut conn, card_id).await.map_err(card_error)?;
    drop(conn);
    let wanted = match (&payload, &card) {
        (ContactWritePayload::Upsert { .. }, Some(card)) => card.pending_op == "upsert",
        (ContactWritePayload::Delete { .. }, Some(card)) => card.pending_op == "delete",
        _ => false,
    };
    if !wanted || !card.is_some_and(|card| matches!(card.sync_state.as_str(), "pending" | "failed"))
    {
        return Ok(());
    }
    let session = Session::open(pool, &action.account_id, endpoints).await?;
    let client = crate::utils::http::client();
    run_write(pool, &session, &client, &action.account_id, payload).await
}

/// The queue runs one action per account, so a long pull must not keep a write,
/// and the mail behind it, waiting: past this the write is retried later.
const TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

pub async fn run_write(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    account_id: &str,
    payload: ContactWritePayload,
) -> SyncResult<()> {
    // A group delete waits for a write that may name the group, and the reverse.
    let _turn = match session {
        Session::Google { .. } => Some(
            tokio::time::timeout(TURN_WAIT, super::groups::turn(account_id))
                .await
                .map_err(|_| SyncError::Transient("contacts are being synced".into()))?,
        ),
        _ => None,
    };
    match payload {
        ContactWritePayload::Upsert { card_id } => {
            run_upsert(pool, session, client, &card_id).await
        }
        ContactWritePayload::Delete { card_id } => {
            run_delete(pool, session, client, &card_id).await
        }
    }
}

/// A permanent refusal is the card's state too, so it can be shown and retried.
async fn fail_card(pool: &SqlitePool, card_id: &str, error: SyncError) -> SyncError {
    if let SyncError::Permanent(message) = &error {
        let key = if message.starts_with("backend.errors.") {
            message.as_str()
        } else {
            "backend.errors.contactWriteFailed"
        };
        if let Ok(mut conn) = pool.acquire().await {
            let _ = store::set_failed(&mut conn, card_id, key).await;
        }
    }
    error
}

enum Step {
    /// Read the card again and go on.
    Again,
    Done,
}

async fn run_upsert(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card_id: &str,
) -> SyncResult<()> {
    for _ in 0..ATTEMPTS {
        let mut conn = pool.acquire().await.map_err(db_error)?;
        let Some(card) = store::get(&mut conn, card_id).await.map_err(card_error)? else {
            return Ok(());
        };
        if !matches!(card.sync_state.as_str(), "pending" | "failed") || card.pending_op != "upsert"
        {
            return Ok(());
        }
        drop(conn);
        let step = match card.remote_id.clone() {
            None => create_step(pool, session, client, &card).await,
            Some(remote_id) => update_step(pool, session, client, &card, &remote_id).await,
        };
        match step {
            Ok(Step::Done) => return Ok(()),
            Ok(Step::Again) => {}
            Err(error) => return Err(fail_card(pool, card_id, error).await),
        }
    }
    Err(SyncError::Transient(
        "contact kept changing on the server".into(),
    ))
}

async fn create_step(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card: &ContactCard,
) -> SyncResult<Step> {
    let mut conn = pool.acquire().await.map_err(db_error)?;
    let key = match &card.create_key {
        Some(key) => key.clone(),
        None => {
            let key = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "UPDATE contact_cards SET create_key = ? WHERE id = ? AND create_key IS NULL",
            )
            .bind(&key)
            .bind(&card.id)
            .execute(&mut *conn)
            .await
            .map_err(db_error)?;
            key
        }
    };
    drop(conn);
    // An earlier attempt may have arrived without its answer: look before repeating.
    if card.create_payload.is_some() {
        if let Some(found) = session
            .find_created(client, &key, card.create_href.as_deref())
            .await
            .map_err(sync_error)?
        {
            return adopt(pool, card, &found).await;
        }
        // Not there, but the attempt's outcome is unknown. Only the user's own
        // retry (which releases it) sends again; a pull that finds it adopts it.
        if card.create_sent_at.is_some() {
            return Err(SyncError::Permanent(CREATE_UNCERTAIN_KEY.into()));
        }
    }
    let href = session
        .target(client, card.create_href.as_deref())
        .await
        .map_err(sync_error)?;
    // Claim the send: a card deleted or edited since it was read sends nothing.
    let mut conn = pool.acquire().await.map_err(db_error)?;
    let claimed = store::claim_create(
        &mut conn,
        &card.id,
        card.revision,
        &card.fields,
        href.as_deref(),
        false,
    )
    .await
    .map_err(card_error)?;
    if !claimed {
        return Ok(Step::Again);
    }
    drop(conn);
    match session
        .create(client, &card.fields, &key, href.as_deref())
        .await
    {
        Ok(written) => {
            record_written(pool, session, card, &written).await?;
            Ok(Step::Done)
        }
        // The resource name is taken: the earlier attempt did arrive.
        Err(RemoteError::Conflict) => match session
            .find_created(client, &key, href.as_deref())
            .await
            .map_err(sync_error)?
        {
            Some(found) => adopt(pool, card, &found).await,
            // Something else sits there: the create stays unresolved.
            None => Err(SyncError::Permanent(CREATE_UNCERTAIN_KEY.into())),
        },
        // A timeout or a lost answer: the server may have made the card.
        Err(RemoteError::Transient(_)) => Err(SyncError::Permanent(CREATE_UNCERTAIN_KEY.into())),
        // Refused outright: nothing was created, so a later send is a first one.
        Err(error) => {
            if let Ok(mut conn) = pool.acquire().await {
                let _ = store::release_create(&mut conn, &card.id).await;
            }
            Err(sync_error(error))
        }
    }
}

/// The write reached the server: record it, with the name Google made of it.
async fn record_written(
    pool: &SqlitePool,
    session: &Session,
    card: &ContactCard,
    written: &Written,
) -> SyncResult<()> {
    // One write transaction: no edit can land between these steps.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    let matched = store::mark_synced(
        &mut tx,
        card,
        &written.remote_id,
        written.etag.as_deref(),
        written.raw.as_deref(),
    )
    .await
    .map_err(card_error)?;
    let composed = match (session, &written.raw) {
        (Session::Google { .. }, Some(raw)) => serde_json::from_str(raw)
            .ok()
            .and_then(|person| google_person_to_card(&person))
            .map(|remote| remote.fields)
            .filter(|fields| fields.display_name.is_some()),
        _ => None,
    };
    if let (true, Some(names)) = (matched, composed) {
        store::set_server_names(&mut tx, &card.id, card.revision, &names)
            .await
            .map_err(card_error)?;
    }
    tx.commit().await.map_err(db_error)
}

/// The server holds this card already; continue as an edit of what it holds,
/// or, when it is not what was sent, park the card for the user's choice. Only
/// while the card is still the revision this was decided on.
async fn adopt(pool: &SqlitePool, card: &ContactCard, found: &RemoteCard) -> SyncResult<Step> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    if !unchanged_since(&mut tx, card).await? {
        return Ok(Step::Again);
    }
    store::adopt_found(&mut tx, card, found)
        .await
        .map_err(card_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(Step::Again)
}

async fn unchanged_since(tx: &mut sqlx::SqliteConnection, card: &ContactCard) -> SyncResult<bool> {
    let current = store::revision_of(tx, &card.id).await.map_err(card_error)?;
    Ok(current.is_some_and(|(revision, state, op)| {
        revision == card.revision
            && matches!(state.as_str(), "pending" | "failed")
            && op == card.pending_op
    }))
}

async fn update_step(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card: &ContactCard,
    remote_id: &str,
) -> SyncResult<Step> {
    let etag = card.etag.clone().filter(|etag| !etag.trim().is_empty());
    let (Some(etag), Some(raw)) = (etag, card.remote_raw.clone()) else {
        // No etag or no copy to patch: read the server's before writing.
        return refetch(pool, session, client, card, remote_id, Refetch::Unsendable).await;
    };
    let base = card.base.clone().unwrap_or_default();
    match session
        .update(client, card, remote_id, &etag, &raw, &base)
        .await
    {
        Ok(written) => {
            record_written(pool, session, card, &written).await?;
            Ok(Step::Done)
        }
        Err(RemoteError::Conflict) => {
            refetch(pool, session, client, card, remote_id, Refetch::Refused).await
        }
        // Gone on the server: whether to bring it back is the user's decision.
        Err(RemoteError::NotFound) => settle(pool, card, Settled::ServerGone).await,
        Err(error) => Err(sync_error(error)),
    }
}

/// What a round trip decided, to be recorded in one transaction.
enum Settled<'a> {
    /// The server's copy is gone while a change is queued.
    ServerGone,
    /// The server's copy changed while a change is queued.
    Changed(&'a RemoteCard),
    /// The server's copy is what the edit was made on, under a new etag.
    Rebased(&'a RemoteCard),
    /// The delete was carried out.
    Deleted,
}

/// Record the outcome of a network round trip in one transaction, but only if
/// the card is still the revision the round trip was decided on; otherwise the
/// result is dropped and the card is read again.
async fn settle(pool: &SqlitePool, card: &ContactCard, outcome: Settled<'_>) -> SyncResult<Step> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    if !unchanged_since(&mut tx, card).await? {
        return Ok(Step::Again);
    }
    let id = card.id.as_str();
    match &outcome {
        Settled::ServerGone => store::set_conflict(&mut tx, id, "deleted", None).await,
        Settled::Changed(remote) => store::set_conflict(&mut tx, id, "changed", Some(remote)).await,
        Settled::Rebased(remote) => {
            store::set_remote_state(
                &mut tx,
                id,
                remote.etag.as_deref(),
                &remote.extra,
                remote.raw.as_deref(),
            )
            .await
        }
        Settled::Deleted => store::delete(&mut tx, id).await,
    }
    .map_err(card_error)?;
    tx.commit().await.map_err(db_error)?;
    Ok(Step::Done)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refetch {
    /// No etag or no representation is stored, so nothing can be sent yet.
    Unsendable,
    /// The server refused the stored etag: its copy has changed.
    Refused,
}

/// Read the server's copy. A refused etag is always a conflict, and so is a copy
/// under another etag than the stored one. With no etag stored, a copy that is
/// what the edit was made on lets the edit be sent. Nothing is merged.
async fn refetch(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card: &ContactCard,
    remote_id: &str,
    why: Refetch,
) -> SyncResult<Step> {
    let remote = match session.get(client, remote_id).await {
        Ok(remote) => remote,
        Err(RemoteError::NotFound) => return settle(pool, card, Settled::ServerGone).await,
        Err(error) => return Err(sync_error(error)),
    };
    let mut base = card.base.clone().unwrap_or_else(|| card.fields.clone());
    // A copy stored before memberships were read says nothing about them.
    let unread_groups = card
        .remote_raw
        .as_deref()
        .is_some_and(|raw| !raw.contains("\"memberships\""));
    if card.provider == "google" && unread_groups && base.groups == card.fields.groups {
        base.groups = remote.fields.groups.clone();
    }
    let stored = card.etag.as_deref().filter(|etag| !etag.trim().is_empty());
    let unmoved = match (why, stored) {
        (Refetch::Refused, _) => false,
        (Refetch::Unsendable, Some(stored)) => remote.etag.as_deref() == Some(stored),
        (Refetch::Unsendable, None) => base == remote.fields,
    };
    if unmoved {
        return match settle(pool, card, Settled::Rebased(&remote)).await? {
            Step::Done => Ok(Step::Again),
            step => Ok(step),
        };
    }
    settle(pool, card, Settled::Changed(&remote)).await
}

async fn run_delete(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card_id: &str,
) -> SyncResult<()> {
    for _ in 0..ATTEMPTS {
        let mut conn = pool.acquire().await.map_err(db_error)?;
        let Some(card) = store::get(&mut conn, card_id).await.map_err(card_error)? else {
            return Ok(());
        };
        drop(conn);
        if !matches!(card.sync_state.as_str(), "pending" | "failed") || card.pending_op != "delete"
        {
            return Ok(());
        }
        match delete_step(pool, session, client, &card).await {
            Ok(Step::Done) => return Ok(()),
            Ok(Step::Again) => {}
            Err(error) => return Err(fail_card(pool, card_id, error).await),
        }
    }
    Err(SyncError::Transient(
        "contact kept changing on the server".into(),
    ))
}

async fn finish_delete(pool: &SqlitePool, card: &ContactCard) -> SyncResult<Step> {
    // The tombstone stays: it retires when a later listing shows the card gone.
    settle(pool, card, Settled::Deleted).await
}

async fn delete_step(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    card: &ContactCard,
) -> SyncResult<Step> {
    // A create whose answer was lost may have left a card behind: find it
    // first, and treat it like any other copy of ours (a changed one is a conflict).
    let (remote_id, etag, base) = match &card.remote_id {
        Some(remote_id) => (remote_id.clone(), card.etag.clone(), card.base.clone()),
        None => {
            let (true, Some(key)) = (card.create_payload.is_some(), &card.create_key) else {
                return finish_delete(pool, card).await;
            };
            return match session
                .find_created(client, key, card.create_href.as_deref())
                .await
                .map_err(sync_error)?
            {
                Some(found) => adopt(pool, card, &found).await,
                None => finish_delete(pool, card).await,
            };
        }
    };
    let remote = match session.get(client, &remote_id).await {
        Ok(remote) => remote,
        Err(RemoteError::NotFound) => return finish_delete(pool, card).await,
        Err(error) => return Err(sync_error(error)),
    };
    // Changed since this device last saw it: deleting it is the user's call.
    let changed = match (&etag, &remote.etag) {
        (Some(ours), Some(theirs)) => ours != theirs,
        _ => base.as_ref().is_some_and(|base| *base != remote.fields),
    };
    if changed {
        return settle(pool, card, Settled::Changed(&remote)).await;
    }
    match session
        .delete(client, &remote_id, remote.etag.as_deref())
        .await
    {
        Ok(()) | Err(RemoteError::NotFound) => finish_delete(pool, card).await,
        // Changed between the read and the delete: look again.
        Err(RemoteError::Conflict) => Ok(Step::Again),
        Err(error) => Err(sync_error(error)),
    }
}

/// An account that can hold contacts, and whether this device may write them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactDestination {
    pub account_id: String,
    pub email: String,
    pub provider: CardProvider,
    pub can_write: bool,
}

/// One account's destination, for a card opened on its own.
pub async fn contact_destination(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Option<ContactDestination>, CardError> {
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(pool)
        .await?;
    let Some(email) = email else {
        return Ok(None);
    };
    Ok(account_target(pool, account_id)
        .await
        .ok()
        .map(|(provider, can_write)| ContactDestination {
            account_id: account_id.to_owned(),
            email,
            provider,
            can_write,
        }))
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
