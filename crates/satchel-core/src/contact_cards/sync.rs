//! Pulling provider address books into cards.
//!
//! A pull never overwrites a card with unsent changes: its write finds the
//! server's newer etag and merges (see `writeback`).

use sqlx::SqlitePool;

use super::remote::{RemoteCard, RemoteError};
use super::CardProvider;
use crate::db::contact_cards::{self as store, CardError, NewCard};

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
) -> Result<PullSummary, CardError> {
    let mut summary = PullSummary::default();
    let tombstones = {
        let mut conn = pool.acquire().await?;
        store::tombstones(&mut conn, account_id).await?
    };
    let seen: std::collections::HashSet<&str> =
        cards.iter().map(|card| card.remote_id.as_str()).collect();

    for batch in cards.chunks(PULL_BATCH) {
        let mut tx = pool.begin().await?;
        for remote in batch {
            if tombstones.contains(&remote.remote_id) {
                continue;
            }
            match store::find_by_remote(&mut tx, account_id, &remote.remote_id).await? {
                None => {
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
                            strict: false,
                        },
                    )
                    .await?;
                    summary.created += 1;
                }
                Some(card) if card.sync_state == "synced" => {
                    let unchanged = remote.etag.is_some() && remote.etag == card.etag;
                    if !unchanged && (remote.fields != card.fields || remote.etag != card.etag) {
                        store::apply_remote(
                            &mut tx,
                            &card.id,
                            &remote.fields,
                            remote.etag.as_deref(),
                            &remote.extra,
                        )
                        .await?;
                        summary.updated += 1;
                    }
                }
                Some(_) => {}
            }
        }
        tx.commit().await?;
    }

    // Deleted on the server. An empty listing next to a populated book is
    // treated as a failed read, not as "everything was deleted".
    let mut conn = pool.acquire().await?;
    let known = store::remote_ids(&mut conn, account_id).await?;
    let synced = known
        .iter()
        .filter(|(_, _, state)| state == "synced")
        .count();
    if !cards.is_empty() || synced <= 5 {
        for (id, remote_id, state) in known {
            if state == "synced" && !seen.contains(remote_id.as_str()) {
                store::delete(&mut conn, &id).await?;
                summary.removed += 1;
            }
        }
    }
    // A tombstone whose card is gone from the listing has done its job.
    for remote_id in &tombstones {
        if !seen.contains(remote_id.as_str()) {
            store::remove_tombstone(&mut conn, account_id, remote_id).await?;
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
    let (card_provider, listed) = match provider {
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
            (CardProvider::Google, google.list().await)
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
            (CardProvider::Graph, graph.list().await)
        }
    };
    let cards = listed.map_err(|error| match error {
        RemoteError::Permanent(message) | RemoteError::Transient(message) => message,
        other => format!("{other:?}"),
    })?;
    apply_pull(pool, account_id, card_provider, cards)
        .await
        .map_err(|error| error.to_string())
}
