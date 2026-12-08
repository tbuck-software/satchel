//! Creating, renaming and deleting Google contact groups. These go to the
//! server at once rather than through the queue, so a group only ever exists
//! here as the server has it. Membership is part of the card (`writeback`).

use sqlx::SqlitePool;

use super::remote::{GoogleClient, RemoteError};
use super::writeback::Session;
use crate::db::contact_cards::CardError;
use crate::db::contact_groups::{self as store, ContactGroup};

const NAME_KEY: &str = "backend.errors.contactGroupName";
const MISSING_KEY: &str = "backend.errors.contactGroupMissing";
const READ_ONLY_KEY: &str = "backend.errors.contactGroupReadOnly";
/// The name is taken, or the group changed on the server meanwhile.
const CONFLICT_KEY: &str = "backend.errors.contactGroupConflict";
const FAILED_KEY: &str = "backend.errors.contactGroupFailed";

fn google<'a>(
    session: &'a Session,
    client: &'a reqwest::Client,
) -> Result<GoogleClient<'a>, CardError> {
    match session {
        Session::Google { token, base } => Ok(GoogleClient {
            client,
            token,
            base,
        }),
        _ => Err(CardError::AccountUnsupported),
    }
}

fn refused(error: RemoteError) -> CardError {
    match error {
        RemoteError::Conflict => CardError::Group(CONFLICT_KEY),
        RemoteError::NotFound => CardError::Group(MISSING_KEY),
        RemoteError::Forbidden => CardError::WritePermissionRequired,
        other => {
            tracing::warn!(error = ?other, "contact group request failed");
            CardError::Group(FAILED_KEY)
        }
    }
}

fn clean_name(name: &str) -> Result<&str, CardError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CardError::Group(NAME_KEY));
    }
    Ok(name)
}

/// A stored user group; its resource name is the only one ever put in a URL.
async fn user_group(
    pool: &SqlitePool,
    account_id: &str,
    resource_name: &str,
) -> Result<ContactGroup, CardError> {
    let mut conn = pool.acquire().await?;
    let group = store::get(&mut conn, account_id, resource_name)
        .await?
        .ok_or(CardError::Group(MISSING_KEY))?;
    if group.system {
        return Err(CardError::Group(READ_ONLY_KEY));
    }
    Ok(group)
}

async fn stored(
    pool: &SqlitePool,
    account_id: &str,
    resource_name: &str,
) -> Result<ContactGroup, CardError> {
    let mut conn = pool.acquire().await?;
    store::get(&mut conn, account_id, resource_name)
        .await?
        .ok_or(CardError::Group(MISSING_KEY))
}

/// Read the groups again after a refusal, so the next try is made on what the
/// server holds now.
async fn relist(pool: &SqlitePool, server: &GoogleClient<'_>, account_id: &str) {
    if let Ok(groups) = server.list_groups().await {
        if let Err(error) = store::replace(pool, account_id, &groups).await {
            tracing::warn!(error = ?error, "contact group refresh failed");
        }
    }
}

pub async fn create_group(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    account_id: &str,
    name: &str,
) -> Result<ContactGroup, CardError> {
    let name = clean_name(name)?;
    let server = google(session, client)?;
    let group = match server.create_group(name).await {
        Ok(group) => group,
        Err(error) => {
            relist(pool, &server, account_id).await;
            return Err(refused(error));
        }
    };
    let mut conn = pool.acquire().await?;
    store::upsert(&mut conn, account_id, &group).await?;
    drop(conn);
    stored(pool, account_id, &group.resource_name).await
}

pub async fn rename_group(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    account_id: &str,
    resource_name: &str,
    name: &str,
) -> Result<ContactGroup, CardError> {
    let name = clean_name(name)?;
    let group = user_group(pool, account_id, resource_name).await?;
    let server = google(session, client)?;
    let renamed = match server
        .rename_group(&group.resource_name, name, group.etag.as_deref())
        .await
    {
        Ok(renamed) => renamed,
        Err(error) => {
            relist(pool, &server, account_id).await;
            return Err(refused(error));
        }
    };
    let mut conn = pool.acquire().await?;
    store::upsert(&mut conn, account_id, &renamed).await?;
    drop(conn);
    stored(pool, account_id, resource_name).await
}

/// Delete the group; its contacts stay.
pub async fn delete_group(
    pool: &SqlitePool,
    session: &Session,
    client: &reqwest::Client,
    account_id: &str,
    resource_name: &str,
) -> Result<(), CardError> {
    let group = user_group(pool, account_id, resource_name).await?;
    let server = google(session, client)?;
    match server.delete_group(&group.resource_name).await {
        Ok(()) | Err(RemoteError::NotFound) => {}
        Err(error) => return Err(refused(error)),
    }
    store::remove(pool, account_id, resource_name).await?;
    Ok(())
}
