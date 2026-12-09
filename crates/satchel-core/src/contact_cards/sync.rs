//! Pulling provider address books into cards.
//!
//! A pull never overwrites a card with unsent changes: its write finds the
//! server's newer etag and merges (see `writeback`).

use sqlx::SqlitePool;

use super::remote::{RemoteCard, RemoteError};
use super::CardProvider;
use crate::db::contact_cards::{self as store, CardError, NewCard, PullGuard};

/// Rows per transaction: a first pull of a large address book must not hold
/// the write lock for its whole length.
const PULL_BATCH: usize = 200;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PullSummary {
    pub created: usize,
    pub updated: usize,
    pub removed: usize,
}

/// Apply a complete listing of one account's address book.
pub async fn apply_pull(
    pool: &SqlitePool,
    account_id: &str,
    provider: CardProvider,
    cards: Vec<RemoteCard>,
    started_at: &str,
) -> Result<PullSummary, CardError> {
    apply_pull_listing(pool, account_id, provider, cards, Vec::new(), started_at).await
}

/// `started_at` is when the listing began. It is older than anything this
/// device did since, so it may only change a card that was last settled before
/// it, and only while the card is still the revision it was read at; a newer
/// local edit, create or delete wins over it.
///
/// `skipped` are remote ids the listing showed but whose card was over a
/// parser bound: present on the server, so not deleted, but not applied.
pub async fn apply_pull_listing(
    pool: &SqlitePool,
    account_id: &str,
    provider: CardProvider,
    cards: Vec<RemoteCard>,
    skipped: Vec<String>,
    started_at: &str,
) -> Result<PullSummary, CardError> {
    let mut summary = PullSummary::default();
    let seen: std::collections::HashSet<&str> = cards
        .iter()
        .map(|card| card.remote_id.as_str())
        .chain(skipped.iter().map(String::as_str))
        .collect();

    for batch in cards.chunks(PULL_BATCH) {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        // Read inside the transaction: a write may have settled since the listing began.
        let stored = store::remote_index(&mut tx, account_id).await?;
        for remote in batch {
            let Some(entry) = stored.get(&remote.remote_id) else {
                // A delete decided here keeps the card away, checked in this
                // transaction: one decided after the listing began counts too.
                if store::has_tombstone(&mut tx, account_id, &remote.remote_id).await? {
                    continue;
                }
                // Our own create that this listing met before its answer did.
                if let Some(key) = &remote.create_key {
                    if let Some(pending) =
                        store::find_pending_create(&mut tx, account_id, key).await?
                    {
                        store::adopt_found(&mut tx, &pending, remote).await?;
                        continue;
                    }
                }
                store::insert(
                    &mut tx,
                    NewCard {
                        id: &format!("card-{}", uuid::Uuid::new_v4()),
                        account_id: Some(account_id),
                        provider: provider.as_str(),
                        remote_id: Some(&remote.remote_id),
                        etag: remote.etag.as_deref(),
                        fields: &remote.fields,
                        sync_state: "synced",
                        extra: &remote.extra,
                        raw: remote.raw.as_deref(),
                        create_key: None,
                        strict: false,
                    },
                )
                .await?;
                summary.created += 1;
                continue;
            };
            // Groups are compared too: cards pulled before they were read have none.
            let unchanged = remote.etag.is_some()
                && remote.etag == entry.etag
                && remote.fields.groups == entry.groups;
            if entry.sync_state == "synced" && entry.pending_op == "upsert" && !unchanged {
                let applied = store::apply_remote_where(
                    &mut tx,
                    &entry.id,
                    &remote.fields,
                    remote.etag.as_deref(),
                    &remote.extra,
                    remote.raw.as_deref(),
                    Some(PullGuard {
                        revision: entry.revision,
                        listed_after: started_at,
                    }),
                )
                .await?;
                summary.updated += usize::from(applied);
            }
        }
        tx.commit().await?;
    }

    // Deleted on the server. An empty listing next to a populated book is
    // treated as a failed read, not as "everything was deleted".
    let mut conn = pool.acquire().await?;
    let known = store::remote_index(&mut conn, account_id).await?;
    let synced = known
        .values()
        .filter(|entry| entry.sync_state == "synced")
        .count();
    if !cards.is_empty() || !skipped.is_empty() || synced <= 5 {
        for (remote_id, entry) in known {
            let settled_before = entry.synced_at.as_deref().is_none_or(|at| at < started_at);
            if entry.sync_state == "synced"
                && entry.pending_op == "upsert"
                && settled_before
                && !seen.contains(remote_id.as_str())
                && store::delete_if_unchanged(&mut conn, &entry.id, entry.revision, started_at)
                    .await?
            {
                summary.removed += 1;
            }
        }
    }
    // A tombstone retires only when a listing that began after the delete was
    // decided no longer shows the card: an earlier one may simply be stale.
    // Read now, not before the listing was applied.
    for (remote_id, decided_at) in store::tombstones(&mut conn, account_id).await? {
        if !seen.contains(remote_id.as_str()) && decided_at.as_str() < started_at {
            store::remove_tombstone(&mut conn, account_id, &remote_id).await?;
        }
    }
    Ok(summary)
}

/// Fetch and apply the address book of a Google or Outlook account.
pub async fn pull_oauth_account(
    pool: &SqlitePool,
    account_id: &str,
    provider: crate::utils::oauth::OAuthProvider,
    endpoints: &super::writeback::Endpoints,
) -> Result<PullSummary, String> {
    use crate::utils::oauth::{
        access_token_from_account_config, fresh_account_config_for_provider, OAuthProvider,
    };
    let config = fresh_account_config_for_provider(pool, account_id, provider)
        .await
        .map_err(|error| error.encoded())?;
    let client = crate::utils::http::client();
    let (started_at, listed) = match provider {
        OAuthProvider::Gmail => {
            // Without any contacts grant the address book is not ours to read.
            if crate::utils::oauth::google_contacts_read_granted(&config) == Some(false) {
                return Ok(PullSummary::default());
            }
            let token = access_token_from_account_config(provider, &config)
                .await
                .map_err(|error| error.encoded())?;
            let google = super::remote::GoogleClient {
                client: &client,
                token: &token,
                base: &endpoints.google,
            };
            return pull_google(pool, &google, account_id).await;
        }
        OAuthProvider::Outlook => {
            let token = access_token_from_account_config(provider, &config)
                .await
                .map_err(|error| error.encoded())?;
            let graph = super::remote::GraphClient {
                client: &client,
                token: &token,
                base: &endpoints.graph,
            };
            let started_at = chrono::Utc::now().to_rfc3339();
            (started_at, graph.list().await)
        }
    };
    let cards = listed.map_err(listing_error)?;
    apply_pull(pool, account_id, CardProvider::Graph, cards, &started_at)
        .await
        .map_err(|error| error.to_string())
}

/// Groups and people of one Google account, listed and stored in the account's
/// turn: a group deleted meanwhile cannot come back with an older listing.
pub(super) async fn pull_google(
    pool: &SqlitePool,
    google: &super::remote::GoogleClient<'_>,
    account_id: &str,
) -> Result<PullSummary, String> {
    let _turn = super::groups::turn(account_id).await;
    let started_at = chrono::Utc::now().to_rfc3339();
    // The names behind the cards' groups; the cards do not wait for them.
    super::groups::relist(pool, google, account_id).await;
    let cards = google.list().await.map_err(listing_error)?;
    apply_pull(pool, account_id, CardProvider::Google, cards, &started_at)
        .await
        .map_err(|error| error.to_string())
}

fn listing_error(error: RemoteError) -> String {
    match error {
        RemoteError::Permanent(message) | RemoteError::Transient(message) => message,
        other => format!("{other:?}"),
    }
}
