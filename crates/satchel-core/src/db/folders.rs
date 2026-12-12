use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{Executor, Sqlite, SqlitePool, Transaction};
use thiserror::Error;

use crate::sync::{
    queue::{QueuedAction, SyncQueue},
    remote_mutations::{enqueue_folder_mutation, RemoteMutationPayload, ACTION_REMOTE_MUTATION},
};

/// Derive a new mail-folder identity without discarding any provider bytes.
/// The account owns the provider namespace, so every folder creator uses the
/// same mail namespace even before its remote folders have been listed.
pub fn folder_db_id(account_id: &str, remote_folder_id: &str) -> String {
    crate::sync::provider_identity::provider_local_id(
        "fld",
        "mail",
        &[account_id, remote_folder_id],
    )
}

/// Preserve an existing folder's identity, including all persisted references.
/// Only folders that have never been stored receive a newly derived ID.
pub async fn resolve_provider_folder_id<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    account_id: &str,
    remote_folder_id: &str,
) -> Result<String, sqlx::Error> {
    let derived = folder_db_id(account_id, remote_folder_id);
    let (existing, derived_occupied): (Option<String>, bool) = sqlx::query_as(
        "SELECT (SELECT id FROM folders WHERE account_id = ? AND COALESCE(remote_id, full_path) = ?),
                EXISTS(SELECT 1 FROM folders WHERE id = ?)",
    )
    .bind(account_id)
    .bind(remote_folder_id)
    .bind(&derived)
    .fetch_one(executor)
    .await?;
    // A rename keeps its original ID. A later mailbox at the old name
    // must not take over that row and all the messages attached to it.
    Ok(existing.unwrap_or_else(|| {
        if derived_occupied {
            format!("fld-{}", uuid::Uuid::new_v4())
        } else {
            derived
        }
    }))
}

/// The folder a type resolves to when something files mail into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderChoice {
    pub id: String,
    /// The mailbox name provider operations (APPEND, MOVE) target.
    pub remote_path: String,
    pub name: String,
}

/// Plain names per type, compared against the last path segment.
fn canonical_folder_names(folder_type: &str) -> &'static [&'static str] {
    match folder_type {
        "sent" => &["sent", "gesendet"],
        "drafts" => &["drafts", "entwürfe"],
        "trash" => &["trash", "papierkorb"],
        "archive" => &["archive", "archiv"],
        "spam" => &["spam", "junk"],
        "inbox" => &["inbox"],
        _ => &[],
    }
}

/// The one folder of `folder_type` every path files into.
///
/// Accounts often have several (`Sent` next to Apple Mail's `Sent Messages`,
/// `Archive` next to `Archiv`). Every remote operation and its local
/// projection must agree, or mail lands in one folder and its local copy in
/// another. Order: declared by the server (RFC 6154 SPECIAL-USE), then the
/// one with the most threads, then a plain name, then the oldest row.
/// `updated_at` must not decide: every folder listing rewrites it.
pub async fn preferred_folder_of_type<'e>(
    executor: impl Executor<'e, Database = Sqlite>,
    account_id: &str,
    folder_type: &str,
) -> Result<Option<FolderChoice>, sqlx::Error> {
    let folder_type = folder_type.trim().to_ascii_lowercase();
    let names = serde_json::to_string(canonical_folder_names(&folder_type))
        .unwrap_or_else(|_| "[]".to_string());
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT f.id, COALESCE(NULLIF(TRIM(f.remote_id), ''), f.full_path), f.name FROM folders f
         WHERE f.account_id = ? AND LOWER(TRIM(f.folder_type)) = ?
         ORDER BY f.special_use DESC, f.thread_count DESC,
                  EXISTS (SELECT 1 FROM json_each(?) canonical
                          WHERE LOWER(f.name) = canonical.value
                             OR LOWER(f.name) LIKE '%.' || canonical.value
                             OR LOWER(f.name) LIKE '%/' || canonical.value) DESC,
                  f.created_at ASC, f.id ASC
         LIMIT 1",
    )
    .bind(account_id)
    .bind(&folder_type)
    .bind(names)
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|(id, remote_path, name)| FolderChoice {
        id,
        remote_path,
        name,
    }))
}

const PROTECTED_FOLDER_TYPES: &[&str] = &[
    "inbox", "sent", "drafts", "trash", "archive", "spam", "aside",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/db/folders/"))]
pub struct Folder {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub full_path: String,
    pub folder_type: String,
}

#[derive(Debug, Error)]
pub enum FolderError {
    #[error("folder name is empty")]
    NameEmpty,
    #[error("folder name exceeds {max} characters")]
    NameTooLong { max: usize },
    #[error("folder name contains a hierarchy separator")]
    NameContainsSeparator,
    #[error("folder name contains control characters")]
    NameInvalidCharacters,
    #[error("folder was not found")]
    NotFound,
    #[error("system folder {name} is immutable")]
    SystemFolderImmutable { name: String },
    #[error("folder path {path} already exists")]
    AlreadyExists { path: String },
    #[error("folder {name} contains {count} messages")]
    ContainsMessages { name: String, count: i64 },
    #[error("folder {name} contains {count} children")]
    ContainsChildren { name: String, count: i64 },
    #[error("a queued message move still uses this folder")]
    PendingMove,
    #[error("the IMAP folder generation is unknown")]
    UnverifiedImapFolder { account_id: String },
    #[error("the folder already has a pending deletion")]
    PendingDelete,
    #[error("folder persistence failed: {0}")]
    Persistence(#[from] sqlx::Error),
    #[error("folder mutation queue failed: {0}")]
    Queue(String),
}

#[derive(Debug, sqlx::FromRow)]
struct StoredFolder {
    id: String,
    account_id: String,
    name: String,
    full_path: String,
    folder_type: String,
    remote_id: Option<String>,
}

impl StoredFolder {
    fn remote_path(&self) -> &str {
        self.remote_id.as_deref().unwrap_or(&self.full_path)
    }

    fn to_folder(&self) -> Folder {
        Folder {
            id: self.id.clone(),
            account_id: self.account_id.clone(),
            name: self.name.clone(),
            full_path: self.full_path.clone(),
            folder_type: self.folder_type.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImapFolderRename {
    folder_id: String,
    name: String,
    separator: char,
    state: ImapFolderRenameState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ImapFolderRenameState {
    Requested,
    Attempted,
    Applied,
}

pub(crate) const IMAP_FOLDER_RENAME_UNCONFIRMED: &str = "backend.errors.queueFolderChanged";
pub(crate) const IMAP_FOLDER_DELETE_PENDING: &str = "backend.errors.imapFolderDeletePending";

/// Owns custom-folder validation, durable remote intent and local projection.
///
/// Each mutation queues the provider operation before changing the local row.
/// IMAP deletion keeps the row until the provider confirms the delete.
pub struct FolderRepository<'a> {
    pool: &'a SqlitePool,
    queue: &'a SyncQueue,
}

impl<'a> FolderRepository<'a> {
    pub fn new(pool: &'a SqlitePool, queue: &'a SyncQueue) -> Self {
        Self { pool, queue }
    }

    /// Find the account's preferred Abuse folder for provider moves.
    pub async fn preferred_abuse_folder_id(
        &self,
        account_id: &str,
    ) -> Result<Option<String>, FolderError> {
        sqlx::query_scalar(
            "SELECT id
             FROM folders
             WHERE account_id = ?
               AND (LOWER(name) LIKE '%abuse%' OR LOWER(full_path) LIKE '%abuse%')
             ORDER BY CASE WHEN LOWER(name) = 'abuse' THEN 0 ELSE 1 END, name
             LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn create(
        &self,
        account_id: &str,
        name: &str,
        parent_path: Option<&str>,
    ) -> Result<Folder, FolderError> {
        let name = validate_name(name)?;
        let separator = hierarchy_separator(self.pool, account_id).await;
        let full_path = match parent_path.map(str::trim).filter(|path| !path.is_empty()) {
            Some(parent) => format!("{parent}{separator}{name}"),
            None => name.clone(),
        };

        if folder_path_exists(self.pool, account_id, &full_path, None).await? {
            return Err(FolderError::AlreadyExists { path: full_path });
        }

        enqueue_folder_mutation(
            self.pool,
            self.queue,
            account_id,
            RemoteMutationPayload::CreateFolder {
                path: full_path.clone(),
            },
        )
        .await
        .map_err(FolderError::Queue)?;

        let folder = Folder {
            id: resolve_provider_folder_id(self.pool, account_id, &full_path).await?,
            account_id: account_id.to_string(),
            name,
            full_path,
            folder_type: "custom".to_string(),
        };
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO folders(id, account_id, name, full_path, folder_type, remote_id, sync_enabled, created_at, updated_at)
             VALUES(?, ?, ?, ?, 'custom', ?, 1, ?, ?)",
        )
        .bind(&folder.id)
        .bind(&folder.account_id)
        .bind(&folder.name)
        .bind(&folder.full_path)
        .bind(&folder.full_path)
        .bind(&now)
        .bind(&now)
        .execute(self.pool)
        .await?;

        Ok(folder)
    }

    pub async fn rename(&self, folder_id: &str, new_name: &str) -> Result<Folder, FolderError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let folder = load_folder(&mut *tx, folder_id).await?;
        ensure_mutable(&folder)?;
        let name = validate_name(new_name)?;
        let separator = hierarchy_separator(&mut *tx, &folder.account_id).await;
        let parent = folder
            .full_path
            .rsplit_once(separator)
            .map(|(head, _)| head.to_string());
        let new_path = match parent {
            Some(parent) => format!("{parent}{separator}{name}"),
            None => name.clone(),
        };

        if new_path == folder.full_path {
            return Ok(folder.to_folder());
        }

        let imap = account_uses_imap(&mut tx, &folder.account_id).await?;
        let mut renamed = folder.to_folder();
        renamed.name = name;
        renamed.full_path = new_path.clone();
        if imap {
            for rename in queued_folder_renames(&mut tx, &folder.account_id).await? {
                if rename.from_path == folder.remote_path()
                    && rename.to_path == new_path
                    && rename.status != "failed"
                {
                    return Ok(renamed);
                }
                if [folder.remote_path(), new_path.as_str()]
                    .into_iter()
                    .any(|path| rename.overlaps(path))
                {
                    return Err(FolderError::PendingMove);
                }
            }
        }

        if folder_path_exists(&mut *tx, &folder.account_id, &new_path, Some(&folder.id)).await? {
            return Err(FolderError::AlreadyExists { path: new_path });
        }

        ensure_no_folder_move(&mut tx, &folder, separator).await?;
        ensure_no_pending_folder_delete(&mut tx, &folder).await?;
        enqueue_folder_action(
            &mut tx,
            self.queue,
            &folder.account_id,
            RemoteMutationPayload::RenameFolder {
                from_path: folder.remote_path().to_owned(),
                to_path: new_path.clone(),
                imap_rename: imap.then(|| ImapFolderRename {
                    folder_id: folder.id.clone(),
                    name: renamed.name.clone(),
                    separator,
                    state: ImapFolderRenameState::Requested,
                }),
            },
        )
        .await?;

        // A pre-existing destination can have the same UIDVALIDITY. Keep
        // IMAP's confirmed paths attached to their message UIDs until RENAME OK.
        if !imap {
            project_folder_rename(&mut tx, &folder, &renamed.name, &new_path, separator).await?;
        }

        tx.commit().await?;
        self.queue.wake_worker();
        Ok(renamed)
    }

    /// Return whether the local row was removed immediately.
    pub async fn delete(&self, folder_id: &str) -> Result<bool, FolderError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let folder = load_folder(&mut *tx, folder_id).await?;
        ensure_mutable(&folder)?;

        let message_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages WHERE folder_id = ? OR pending_folder_id = ?",
        )
        .bind(&folder.id)
        .bind(&folder.id)
        .fetch_one(&mut *tx)
        .await?;
        if message_count > 0 {
            return Err(FolderError::ContainsMessages {
                name: folder.name,
                count: message_count,
            });
        }

        let separator = hierarchy_separator(&mut *tx, &folder.account_id).await;
        let child_prefix = format!("{}{separator}", folder.full_path);
        let child_prefix_chars = child_prefix.chars().count() as i64;
        let child_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM folders
             WHERE account_id = ? AND SUBSTR(full_path, 1, ?) = ? AND id <> ?",
        )
        .bind(&folder.account_id)
        .bind(child_prefix_chars)
        .bind(&child_prefix)
        .bind(&folder.id)
        .fetch_one(&mut *tx)
        .await?;
        if child_count > 0 {
            return Err(FolderError::ContainsChildren {
                name: folder.name,
                count: child_count,
            });
        }

        ensure_no_folder_move(&mut tx, &folder, separator).await?;
        ensure_no_pending_folder_delete(&mut tx, &folder).await?;
        let (provider, uidvalidity): (String, Option<i64>) = sqlx::query_as(
            "SELECT a.provider, f.uidvalidity FROM folders f
             JOIN accounts a ON a.id = f.account_id WHERE f.id = ?",
        )
        .bind(&folder.id)
        .fetch_one(&mut *tx)
        .await?;
        let uidvalidity = if provider.eq_ignore_ascii_case("imap") {
            ensure_no_unconfirmed_rename(&mut tx, &folder.account_id, folder.remote_path()).await?;
            let generation = uidvalidity
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value != 0)
                .ok_or_else(|| FolderError::UnverifiedImapFolder {
                    account_id: folder.account_id.clone(),
                })?;
            Some(generation)
        } else {
            None
        };
        let remote_path = folder.remote_id.unwrap_or_else(|| folder.full_path.clone());
        enqueue_folder_action(
            &mut tx,
            self.queue,
            &folder.account_id,
            RemoteMutationPayload::DeleteFolder {
                path: remote_path,
                uidvalidity,
                refusal: None,
            },
        )
        .await?;

        if uidvalidity.is_none() {
            sqlx::query("DELETE FROM folders WHERE id = ?")
                .bind(&folder.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.queue.wake_worker();
        Ok(uidvalidity.is_none())
    }
}

async fn project_folder_rename(
    tx: &mut Transaction<'_, Sqlite>,
    folder: &StoredFolder,
    name: &str,
    new_path: &str,
    separator: char,
) -> Result<(), sqlx::Error> {
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE folders SET name = ?, full_path = ?, remote_id = ?, updated_at = ? WHERE id = ?",
    )
    .bind(name)
    .bind(new_path)
    .bind(new_path)
    .bind(&now)
    .bind(&folder.id)
    .execute(&mut **tx)
    .await?;

    let old_prefix = format!("{}{separator}", folder.full_path);
    let new_prefix = format!("{new_path}{separator}");
    let old_prefix_chars = old_prefix.chars().count() as i64;
    sqlx::query(
        "UPDATE folders
         SET full_path = ?1 || SUBSTR(full_path, ?2 + 1),
             remote_id = CASE WHEN SUBSTR(remote_id, 1, ?2) = ?3
                              THEN ?1 || SUBSTR(remote_id, ?2 + 1)
                              ELSE remote_id END,
             updated_at = ?4
         WHERE account_id = ?5 AND id <> ?6 AND SUBSTR(full_path, 1, ?2) = ?3",
    )
    .bind(new_prefix)
    .bind(old_prefix_chars)
    .bind(old_prefix)
    .bind(now)
    .bind(&folder.account_id)
    .bind(&folder.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

impl ImapFolderRename {
    pub(crate) fn ready_for_execution(&self) -> crate::sync::errors::SyncResult<bool> {
        match self.state {
            ImapFolderRenameState::Requested => Ok(true),
            ImapFolderRenameState::Applied => Ok(false),
            ImapFolderRenameState::Attempted => Err(crate::sync::errors::SyncError::Permanent(
                IMAP_FOLDER_RENAME_UNCONFIRMED.into(),
            )),
        }
    }

    pub(crate) async fn execute(
        &self,
        pool: &SqlitePool,
        action: &QueuedAction,
        from_path: &str,
        to_path: &str,
        send: impl std::future::Future<Output = crate::sync::errors::SyncResult<()>>,
    ) -> crate::sync::errors::SyncResult<()> {
        use crate::sync::errors::SyncError;

        let changed = || SyncError::Permanent(IMAP_FOLDER_RENAME_UNCONFIRMED.into());
        let db_error = |error: sqlx::Error| SyncError::Transient(error.to_string());
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
        let folder = self
            .confirmed_source(&mut tx, &action.account_id, from_path)
            .await?;
        if folder_path_exists(&mut *tx, &action.account_id, to_path, Some(&folder.id))
            .await
            .map_err(db_error)?
        {
            return Err(changed());
        }
        set_rename_state(&mut tx, action, "requested", "attempted").await?;
        tx.commit().await.map_err(db_error)?;

        if let Err(error) = send.await {
            // Login errors and tagged rejections are safe to retry. Once
            // the command could have succeeded, keep the attempt fenced.
            if error != changed() {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
                set_rename_state(&mut tx, action, "attempted", "requested").await?;
                tx.commit().await.map_err(db_error)?;
            }
            return Err(error);
        }

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
        let folder = self
            .confirmed_source(&mut tx, &action.account_id, from_path)
            .await?;
        project_folder_rename(&mut tx, &folder, &self.name, to_path, self.separator)
            .await
            .map_err(db_error)?;
        set_rename_state(&mut tx, action, "attempted", "applied").await?;
        tx.commit().await.map_err(db_error)
    }

    async fn confirmed_source(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        account_id: &str,
        from_path: &str,
    ) -> crate::sync::errors::SyncResult<StoredFolder> {
        use crate::sync::errors::SyncError;

        match load_folder(&mut **tx, &self.folder_id).await {
            Ok(folder) if folder.account_id == account_id && folder.remote_path() == from_path => {
                Ok(folder)
            }
            Err(FolderError::Persistence(error)) => Err(SyncError::Transient(error.to_string())),
            _ => Err(SyncError::Permanent(IMAP_FOLDER_RENAME_UNCONFIRMED.into())),
        }
    }
}

async fn set_rename_state(
    tx: &mut Transaction<'_, Sqlite>,
    action: &QueuedAction,
    from: &str,
    to: &str,
) -> crate::sync::errors::SyncResult<()> {
    use crate::sync::errors::SyncError;

    let changed = sqlx::query(
        "UPDATE sync_queue SET payload = json_set(payload, '$.imap_rename.state', ?)
         WHERE id = ? AND account_id = ? AND status = 'sending'
           AND json_extract(payload, '$.imap_rename.state') = ?",
    )
    .bind(to)
    .bind(&action.id)
    .bind(&action.account_id)
    .bind(from)
    .execute(&mut **tx)
    .await
    .map_err(|error| SyncError::Transient(error.to_string()))?;
    if changed.rows_affected() != 1 {
        return Err(SyncError::Permanent(IMAP_FOLDER_RENAME_UNCONFIRMED.into()));
    }
    Ok(())
}

async fn account_uses_imap(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT lower(provider) = 'imap' FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_one(&mut **tx)
        .await
}

#[derive(sqlx::FromRow)]
struct QueuedFolderRename {
    status: String,
    from_path: String,
    to_path: String,
    separator: Option<String>,
}

impl QueuedFolderRename {
    fn contains(&self, parent: &str, child: &str) -> bool {
        let parent = parent.trim();
        let child = child.trim();
        let separator = self
            .separator
            .as_deref()
            .and_then(|value| value.chars().next());
        parent == child
            || child
                .strip_prefix(parent)
                .and_then(|tail| tail.chars().next())
                .is_some_and(|delimiter| match separator {
                    Some(separator) => delimiter == separator,
                    // Legacy actions did not record which delimiter the old
                    // client inferred when it projected the new paths.
                    None => matches!(delimiter, '/' | '.'),
                })
    }

    fn touches(&self, path: &str) -> bool {
        self.contains(&self.from_path, path) || self.contains(&self.to_path, path)
    }

    fn overlaps(&self, path: &str) -> bool {
        self.touches(path)
            || self.contains(path, &self.from_path)
            || self.contains(path, &self.to_path)
    }
}

async fn queued_folder_renames(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> Result<Vec<QueuedFolderRename>, sqlx::Error> {
    sqlx::query_as(
        "SELECT q.status, json_extract(payload, '$.from_path') AS from_path,
                json_extract(payload, '$.to_path') AS to_path,
                json_extract(payload, '$.imap_rename.separator') AS separator
         FROM sync_queue q JOIN accounts a ON a.id = q.account_id
         WHERE q.account_id = ? AND lower(a.provider) = 'imap'
           AND q.action_type = 'remote_mutation'
           AND q.status IN ('pending', 'scheduled', 'sending', 'failed')
           AND (CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END) = 'rename_folder'
           AND CASE WHEN json_valid(payload)
                    THEN json_type(payload, '$.from_path') = 'text'
                         AND json_type(payload, '$.to_path') = 'text'
                         AND json_extract(payload, '$.imap_rename.state') IS NOT 'applied'
               END",
    )
    .bind(account_id)
    .fetch_all(&mut **tx)
    .await
}

async fn ensure_no_unconfirmed_rename(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    path: &str,
) -> Result<(), FolderError> {
    if queued_folder_renames(tx, account_id)
        .await?
        .iter()
        .any(|rename| rename.overlaps(path))
    {
        return Err(FolderError::UnverifiedImapFolder {
            account_id: account_id.to_owned(),
        });
    }
    Ok(())
}

/// A pending IMAP rename reserves both path trees. Check the paths the move
/// will actually send under the same write reservation as the queue insert.
pub(crate) async fn ensure_move_paths_not_renaming(
    tx: &mut Transaction<'_, Sqlite>,
    actions: &[QueuedAction],
) -> Result<(), String> {
    let mut paths_by_account: HashMap<&str, HashSet<&str>> = HashMap::new();
    for action in actions {
        let payload = &action.payload;
        if action.action_type != ACTION_REMOTE_MUTATION
            || !matches!(
                payload.get("kind").and_then(serde_json::Value::as_str),
                Some("move" | "workflow_move" | "blocked_move")
            )
        {
            continue;
        }
        let paths = paths_by_account.entry(&action.account_id).or_default();
        paths.extend(
            payload
                .get("target_remote_folder_id")
                .and_then(serde_json::Value::as_str),
        );
        paths.extend(
            payload
                .get("refs")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|reference| reference.get("source_folder")?.as_str()),
        );
    }
    for (account_id, paths) in paths_by_account {
        let renames = queued_folder_renames(tx, account_id)
            .await
            .map_err(|error| error.to_string())?;
        if renames
            .iter()
            .any(|rename| paths.iter().any(|path| rename.touches(path)))
        {
            return Err(IMAP_FOLDER_RENAME_UNCONFIRMED.into());
        }
    }
    Ok(())
}

pub(crate) async fn invalidate_discarded_legacy_imap_rename(
    tx: &mut Transaction<'_, Sqlite>,
    action_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(include_str!("folders/invalidate_legacy_imap_rename.sql"))
        .bind(action_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn verify_imap_folder_delete(
    pool: &SqlitePool,
    account_id: &str,
    path: &str,
    uidvalidity: u32,
) -> crate::sync::errors::SyncResult<()> {
    use crate::{providers::imap::FOLDER_DELETE_UNVERIFIED, sync::errors::SyncError};

    let unverified = || SyncError::Permanent(FOLDER_DELETE_UNVERIFIED.into());
    let db_error = |error: sqlx::Error| SyncError::Transient(error.to_string());
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
    ensure_no_unconfirmed_rename(&mut tx, account_id, path)
        .await
        .map_err(|error| match error {
            FolderError::Persistence(error) => db_error(error),
            _ => unverified(),
        })?;
    let still_empty: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM folders
         WHERE account_id = ? AND COALESCE(remote_id, full_path) = ? AND uidvalidity = ?
           AND NOT EXISTS (
               SELECT 1 FROM messages WHERE folder_id = folders.id OR pending_folder_id = folders.id
           ))",
    )
    .bind(account_id)
    .bind(path)
    .bind(i64::from(uidvalidity))
    .fetch_one(&mut *tx)
    .await
    .map_err(db_error)?;
    if !still_empty {
        return Err(unverified());
    }
    tx.commit().await.map_err(db_error)
}

/// Remove the local projection after IMAP acknowledged the deletion. Leave a
/// changed row or one with newly attached mail to normal folder reconciliation.
pub(crate) async fn finish_imap_folder_delete(
    pool: &SqlitePool,
    account_id: &str,
    path: &str,
    uidvalidity: u32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM folders
         WHERE account_id = ? AND COALESCE(remote_id, full_path) = ? AND uidvalidity = ?
           AND NOT EXISTS (
               SELECT 1 FROM messages WHERE folder_id = folders.id OR pending_folder_id = folders.id
           )",
    )
    .bind(account_id)
    .bind(path)
    .bind(i64::from(uidvalidity))
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_no_pending_folder_delete(
    tx: &mut Transaction<'_, Sqlite>,
    folder: &StoredFolder,
) -> Result<(), FolderError> {
    if folder_delete_pending(tx, &folder.account_id, folder.remote_path()).await? {
        return Err(FolderError::PendingDelete);
    }
    Ok(())
}

/// A failed request can still run after retry if its confirmation was not
/// consumed. A refused confirmation cannot be reused even if it is requeued.
pub(crate) async fn folder_delete_pending(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    path: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sync_queue
         WHERE account_id = ? AND action_type = 'remote_mutation'
           AND CASE WHEN json_valid(payload)
                    THEN json_extract(payload, '$.kind') = 'delete_folder'
                         AND json_extract(payload, '$.path') = ?
                         AND (status IN ('pending', 'scheduled', 'sending')
                              OR (status = 'failed'
                                  AND json_extract(payload, '$.uidvalidity') > 0
                                  AND json_extract(payload, '$.refusal') IS NULL))
               END)",
    )
    .bind(account_id)
    .bind(path)
    .fetch_one(&mut **tx)
    .await
}

async fn enqueue_folder_action(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    account: &str,
    payload: RemoteMutationPayload,
) -> Result<(), FolderError> {
    let payload = serde_json::to_value(payload).map_err(|e| FolderError::Queue(e.to_string()))?;
    let action = QueuedAction::new(account.into(), ACTION_REMOTE_MUTATION, payload);
    queue
        .enqueue_in_transaction(tx, &action)
        .await
        .map_err(FolderError::Queue)
}

// A rename/delete must not invalidate the immutable source or destination
// identities captured by a pending move, including a move in a child folder.
async fn ensure_no_folder_move(
    tx: &mut Transaction<'_, Sqlite>,
    folder: &StoredFolder,
    separator: char,
) -> Result<(), FolderError> {
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload FROM sync_queue WHERE account_id = ? AND action_type = 'remote_mutation' AND status IN ('pending', 'scheduled', 'sending', 'failed')"
    ).bind(&folder.account_id).fetch_all(&mut **tx).await?;
    let remote = folder.remote_id.as_deref().unwrap_or(&folder.full_path);
    let prefix = format!("{remote}{separator}");
    let touches = |path: &str| path == remote || path.starts_with(&prefix);
    for payload in payloads {
        let Ok(mutation) = serde_json::from_str::<RemoteMutationPayload>(&payload) else {
            continue;
        };
        let (refs, target) = match mutation {
            RemoteMutationPayload::WorkflowMove {
                refs,
                target_remote_folder_id,
                ..
            }
            | RemoteMutationPayload::BlockedMove {
                refs,
                target_remote_folder_id,
                ..
            }
            | RemoteMutationPayload::Move {
                refs,
                target_remote_folder_id,
            } => (refs, target_remote_folder_id),
            _ => continue,
        };
        if touches(&target)
            || refs
                .iter()
                .filter_map(|r| r.source_folder.as_deref())
                .any(touches)
        {
            return Err(FolderError::PendingMove);
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<String, FolderError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(FolderError::NameEmpty);
    }
    if trimmed.len() > 200 {
        return Err(FolderError::NameTooLong { max: 200 });
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(FolderError::NameContainsSeparator);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FolderError::NameInvalidCharacters);
    }
    Ok(trimmed.to_string())
}

async fn hierarchy_separator<'e>(
    pool: impl Executor<'e, Database = Sqlite>,
    account_id: &str,
) -> char {
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT full_path FROM folders
         WHERE account_id = ? AND (full_path LIKE '%/%' OR full_path LIKE '%.%')
         ORDER BY LENGTH(full_path) DESC LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    match existing {
        Some(path) if path.contains('/') => '/',
        Some(path) if path.contains('.') => '.',
        _ => '/',
    }
}

async fn load_folder<'e>(
    pool: impl Executor<'e, Database = Sqlite>,
    folder_id: &str,
) -> Result<StoredFolder, FolderError> {
    sqlx::query_as::<_, StoredFolder>(
        "SELECT id, account_id, name, full_path, folder_type, remote_id
         FROM folders WHERE id = ? LIMIT 1",
    )
    .bind(folder_id)
    .fetch_optional(pool)
    .await?
    .ok_or(FolderError::NotFound)
}

async fn folder_path_exists<'e>(
    pool: impl Executor<'e, Database = Sqlite>,
    account_id: &str,
    full_path: &str,
    excluding_id: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let exists: i64 = sqlx::query_scalar(
        "SELECT EXISTS(
           SELECT 1 FROM folders
           WHERE account_id = ? AND LOWER(full_path) = LOWER(?)
             AND (? IS NULL OR id <> ?)
         )",
    )
    .bind(account_id)
    .bind(full_path)
    .bind(excluding_id)
    .bind(excluding_id)
    .fetch_one(pool)
    .await?;
    Ok(exists != 0)
}

fn ensure_mutable(folder: &StoredFolder) -> Result<(), FolderError> {
    if PROTECTED_FOLDER_TYPES.contains(&folder.folder_type.to_ascii_lowercase().as_str()) {
        return Err(FolderError::SystemFolderImmutable {
            name: folder.name.clone(),
        });
    }
    Ok(())
}

/// The folder's lowercased type, empty when it has none.
pub async fn lowercase_type<'e, E>(
    executor: E,
    folder_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query_scalar("SELECT LOWER(COALESCE(folder_type, '')) FROM folders WHERE id = ?")
        .bind(folder_id)
        .fetch_optional(executor)
        .await
}

#[cfg(test)]
mod tests {
    use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};

    use super::{FolderError, FolderRepository};
    use crate::sync::{
        errors::{SyncError, SyncResult},
        queue::{QueuedAction, SyncQueue},
        remote_mutations::RemoteMutationPayload,
    };

    async fn fresh_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, is_active, created_at, updated_at)
             VALUES ('account', 'Person', 'person@example.test', 'imap', '{}', '', 1, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        pool
    }

    async fn preferred(pool: &SqlitePool, folder_type: &str) -> String {
        super::preferred_folder_of_type(pool, "account", folder_type)
            .await
            .expect("query")
            .expect("folder")
            .remote_path
    }

    async fn claim_rename(pool: &SqlitePool, queue: &SyncQueue) -> QueuedAction {
        let id: String = sqlx::query_scalar(
            "SELECT id FROM sync_queue WHERE json_extract(payload, '$.kind') = 'rename_folder'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        queue.claim_ready(pool, &id).await.unwrap().unwrap()
    }

    async fn run_rename(
        pool: &SqlitePool,
        action: &QueuedAction,
        send: impl std::future::Future<Output = SyncResult<()>>,
    ) -> SyncResult<()> {
        let RemoteMutationPayload::RenameFolder {
            from_path,
            to_path,
            imap_rename: Some(rename),
        } = serde_json::from_value(action.payload.clone()).unwrap()
        else {
            panic!("expected an IMAP rename");
        };
        if rename.ready_for_execution()? {
            rename
                .execute(pool, action, &from_path, &to_path, send)
                .await?;
        }
        Ok(())
    }

    async fn unexpected_rename() -> SyncResult<()> {
        panic!("this rename must not be sent again");
    }

    /// Four archive folders, as on a real account. The newest `updated_at`
    /// (the last one a listing touched) used to win in one path and index
    /// order in another, so a move and its projection disagreed.
    #[tokio::test]
    async fn the_preferred_folder_of_a_type_ignores_listing_order() {
        let pool = fresh_pool().await;
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, thread_count, created_at, updated_at) VALUES
             ('a1', 'account', 'INBOX.Archiv', 'INBOX.Archiv', 'archive', 'INBOX.Archiv', 7, '2026-03-08T01', '2026-11-15T03'),
             ('a2', 'account', 'INBOX.Archive', 'INBOX.Archive', 'archive', 'INBOX.Archive', 3275, '2026-03-08T02', '2026-11-15T01'),
             ('a3', 'account', 'INBOX.Archives', 'INBOX.Archives', 'archive', 'INBOX.Archives', 45, '2026-03-08T00', '2026-11-15T02'),
             ('t1', 'account', 'INBOX.Deleted Messages', 'INBOX.Deleted Messages', 'trash', 'INBOX.Deleted Messages', 0, '2026-03-08T00', '2026-11-15T09'),
             ('t2', 'account', 'INBOX.Trash', 'INBOX.Trash', 'trash', 'INBOX.Trash', 0, '2026-03-08T01', '2026-11-15T00')",
        )
        .execute(&pool)
        .await
        .expect("folders");

        assert_eq!(preferred(&pool, "archive").await, "INBOX.Archive");
        // No mail either side: the plain name beats the older row.
        assert_eq!(preferred(&pool, "trash").await, "INBOX.Trash");

        // The server's own SPECIAL-USE flag decides over both.
        sqlx::query("UPDATE folders SET special_use = 1 WHERE id IN ('a3', 't1')")
            .execute(&pool)
            .await
            .expect("flag");
        assert_eq!(preferred(&pool, "archive").await, "INBOX.Archives");
        assert_eq!(preferred(&pool, "trash").await, "INBOX.Deleted Messages");
    }

    #[tokio::test]
    async fn rename_updates_unicode_and_wildcard_paths_without_touching_neighbors() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);

        let parent = repository
            .create("account", "Büro%", None)
            .await
            .expect("parent");
        let child = repository
            .create("account", "Satchel", Some(&parent.full_path))
            .await
            .expect("child");
        let neighbor = repository
            .create("account", "BüroX", None)
            .await
            .expect("neighbor");
        let neighbor_child = repository
            .create("account", "Other", Some(&neighbor.full_path))
            .await
            .expect("neighbor child");
        let renamed = repository.rename(&parent.id, "Work").await.expect("rename");

        assert_eq!(renamed.full_path, "Work");
        assert_eq!(
            super::load_folder(&pool, &parent.id)
                .await
                .unwrap()
                .remote_path(),
            "Büro%"
        );
        let action = claim_rename(&pool, &queue).await;
        assert!(matches!(
            serde_json::from_value::<RemoteMutationPayload>(action.payload.clone()).expect("payload"),
            RemoteMutationPayload::RenameFolder { from_path, to_path, .. }
                if from_path == "Büro%" && to_path == "Work"
        ));
        run_rename(&pool, &action, async { Ok(()) }).await.unwrap();
        queue.mark_completed(&pool, &action.id).await.unwrap();

        let (child_path, child_remote_id): (String, Option<String>) =
            sqlx::query_as("SELECT full_path, remote_id FROM folders WHERE id = ?")
                .bind(&child.id)
                .fetch_one(&pool)
                .await
                .expect("child paths");
        assert_eq!(child_path, "Work/Satchel");
        assert_eq!(child_remote_id.as_deref(), Some("Work/Satchel"));
        let neighbor_path: String =
            sqlx::query_scalar("SELECT full_path FROM folders WHERE id = ?")
                .bind(&neighbor_child.id)
                .fetch_one(&pool)
                .await
                .expect("neighbor path");
        assert_eq!(neighbor_path, "BüroX/Other");

        let recreated = repository.create("account", "Büro%", None).await.unwrap();
        assert_ne!(recreated.id, parent.id);
        assert_eq!(
            super::load_folder(&pool, &parent.id)
                .await
                .unwrap()
                .remote_path(),
            "Work"
        );
    }

    #[tokio::test]
    async fn failed_imap_rename_cannot_authorize_deleting_an_unrelated_destination() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('source', 'account', 'Old', 'Old', 'custom', 'Old', 71, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            repository.rename("source", "New").await.unwrap().full_path,
            "New"
        );
        assert_eq!(
            repository.rename("source", "New").await.unwrap().full_path,
            "New"
        );
        assert!(matches!(
            repository.rename("source", "Third").await,
            Err(FolderError::PendingMove)
        ));
        let action = claim_rename(&pool, &queue).await;
        assert!(matches!(
            repository.delete("source").await,
            Err(FolderError::UnverifiedImapFolder { .. })
        ));
        let failure = SyncError::Transient("destination already exists on the server".into());
        assert_eq!(
            run_rename(&pool, &action, async { Err(failure.clone()) }).await,
            Err(failure)
        );
        queue
            .mark_failed_permanent(&pool, &action.id, "rename refused")
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('unrelated', 'account', 'New', 'New', 'custom', 'New', 71, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(matches!(
            repository.delete("unrelated").await,
            Err(FolderError::UnverifiedImapFolder { .. })
        ));
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('descendant', 'account', 'Empty', 'New/Empty', 'custom', 'New/Empty', 71, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for folder in ["source", "descendant"] {
            assert!(matches!(
                repository.delete(folder).await,
                Err(FolderError::UnverifiedImapFolder { .. })
            ));
        }
        assert_eq!(
            super::verify_imap_folder_delete(&pool, "account", "New", 71).await,
            Err(SyncError::Permanent(
                crate::providers::imap::FOLDER_DELETE_UNVERIFIED.into()
            ))
        );
        let remote = super::load_folder(&pool, "source").await.unwrap();
        assert_eq!(remote.remote_path(), "Old");
        let payload: String = sqlx::query_scalar("SELECT payload FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["kind"], "rename_folder");
        assert_eq!(
            payload["imap_rename"]["state"], "requested",
            "a tagged rejection is retryable"
        );

        // The conflicting folders are removed externally and sync sees that
        // before the user retries the original rename.
        sqlx::query("DELETE FROM folders WHERE id IN ('unrelated', 'descendant')")
            .execute(&pool)
            .await
            .unwrap();
        queue.requeue(&pool, &action.id).await.unwrap();
        let retry = claim_rename(&pool, &queue).await;
        run_rename(&pool, &retry, async { Ok(()) }).await.unwrap();
        assert_eq!(
            super::load_folder(&pool, "source")
                .await
                .unwrap()
                .remote_path(),
            "New"
        );
        assert!(!repository.delete("source").await.unwrap());
    }

    #[tokio::test]
    async fn discarding_a_legacy_imap_rename_cannot_authorize_delete_on_a_uidvalidity_collision() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        // A pre-upgrade local projection kept Old's generation on New.
        // The unrelated server mailbox at New happens to have generation 71 too.
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('source', 'account', 'New', 'New', 'custom', 'New', 71, '', ''),
                    ('child', 'account', 'Empty', 'New/Empty', 'custom', 'New/Empty', 75, '', ''),
                    ('neighbor', 'account', 'Neighbor', 'Newish/Empty', 'custom', 'Newish/Empty', 76, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut action = QueuedAction::new(
            "account".into(),
            super::ACTION_REMOTE_MUTATION,
            serde_json::json!({"kind": "rename_folder", "from_path": "Old", "to_path": "New"}),
        );
        action.status = "failed".into();
        queue.enqueue(&pool, action.clone()).await.unwrap();
        assert!(matches!(
            repository.delete("child").await,
            Err(FolderError::UnverifiedImapFolder { .. })
        ));

        assert!(
            crate::mail_actions::discard_failed_sync_action(&pool, &action.id)
                .await
                .unwrap()
        );
        assert!(matches!(
            repository.delete("child").await,
            Err(FolderError::UnverifiedImapFolder { .. })
        ));
        for (path, uidvalidity) in [("New", 71), ("New/Empty", 75)] {
            assert_eq!(
                super::verify_imap_folder_delete(&pool, "account", path, uidvalidity).await,
                Err(SyncError::Permanent(
                    crate::providers::imap::FOLDER_DELETE_UNVERIFIED.into()
                ))
            );
        }
        let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(queued, 0);
        super::verify_imap_folder_delete(&pool, "account", "Newish/Empty", 76)
            .await
            .unwrap();

        // A new server read may establish a generation even if the number
        // happens to match the old one. A new delete still needs confirmation.
        sqlx::query("UPDATE folders SET uidvalidity = 75 WHERE id = 'child'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!repository.delete("child").await.unwrap());
    }

    #[tokio::test]
    async fn queued_imap_rename_rejects_later_moves_without_projecting_the_batch() {
        use crate::db::threads::{ThreadError, ThreadRepository};
        use crate::mail_actions::{
            move_inbox_messages_in_transaction, move_threads_to_folder_with_undo,
        };
        use crate::sync::remote_mutations::prepare_blocked_thread_moves_to_folder;

        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('parent', 'account', 'Old', 'Old', 'custom', 'Old', 71, '', ''),
                    ('child', 'account', 'Child', 'Old/Child', 'custom', 'Old/Child', 75, '', ''),
                    ('inbox', 'account', 'Inbox', 'INBOX', 'inbox', 'INBOX', 77, '', ''),
                    ('outside', 'account', 'Outside', 'Oldish/Outside', 'custom', 'Oldish/Outside', 78, '', '');
             INSERT INTO threads (id, account_id, subject, workflow_state, last_message_date, created_at, updated_at)
             VALUES ('inbox-thread', 'account', 'Incoming', 'inbox', '2026-01-01', '', ''),
                    ('child-thread', 'account', 'Filed', 'inbox', '2026-01-01', '', '');
             INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, is_read, remote_id, remote_uid, remote_uidvalidity, created_at, updated_at)
             VALUES ('inbox-mail', 'account', 'inbox', 'inbox-thread', 'x@example.test', '[]', '2026-01-01', 0, '42', 42, 77, '', ''),
                    ('child-mail', 'account', 'child', 'child-thread', 'x@example.test', '[]', '2026-01-01', 0, '44', 44, 75, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        repository.rename("parent", "New").await.unwrap();

        let inbox = ["inbox-thread".to_owned()];
        let child = ["child-thread".to_owned()];
        for target in ["parent", "child"] {
            let error = move_threads_to_folder_with_undo(&pool, &queue, &inbox, target)
                .await
                .unwrap_err();
            assert_eq!(error, super::IMAP_FOLDER_RENAME_UNCONFIRMED);
        }
        let error = move_threads_to_folder_with_undo(
            &pool,
            &queue,
            &[inbox[0].clone(), child[0].clone()],
            "outside",
        )
        .await
        .unwrap_err();
        assert_eq!(error, super::IMAP_FOLDER_RENAME_UNCONFIRMED);

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = move_inbox_messages_in_transaction(&mut tx, &queue, &inbox[0], "child")
            .await
            .unwrap_err();
        assert_eq!(error, super::IMAP_FOLDER_RENAME_UNCONFIRMED);
        tx.rollback().await.unwrap();

        let actions = prepare_blocked_thread_moves_to_folder(&pool, &child[0], "outside")
            .await
            .unwrap();
        let error = ThreadRepository::new(&pool)
            .commit_blocked_moves(&queue, &child, &actions)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ThreadError::Queue(key) if key == super::IMAP_FOLDER_RENAME_UNCONFIRMED)
        );

        let changes: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM sync_queue),
                    (SELECT COUNT(*) FROM mail_action_receipts),
                    (SELECT COUNT(*) FROM messages m JOIN threads t ON t.id = m.thread_id
                     WHERE m.pending_folder_id IS NOT NULL OR m.is_read <> 0 OR t.workflow_state <> 'inbox')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(changes, (1, 0, 0));

        // The rename does not fence another path that merely starts with Old.
        move_threads_to_folder_with_undo(&pool, &queue, &inbox, "outside")
            .await
            .unwrap();
        let rename = claim_rename(&pool, &queue).await;
        run_rename(&pool, &rename, async { Ok(()) }).await.unwrap();
        move_threads_to_folder_with_undo(&pool, &queue, &child, "outside")
            .await
            .unwrap();
        let source: String = sqlx::query_scalar(
            "SELECT json_extract(payload, '$.refs[0].source_folder') FROM sync_queue
             WHERE json_extract(payload, '$.workflow_thread_id') = 'child-thread'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(source, "New/Child");
    }

    #[tokio::test]
    async fn imap_rename_keeps_child_message_identity_and_an_ambiguous_retry_cannot_replay() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('parent', 'account', 'Old', 'Old', 'custom', 'Old', 71, '', ''),
                    ('child', 'account', 'Mail', 'Old/Mail', 'custom', 'Old/Mail', 75, '', ''),
                    ('empty', 'account', 'Empty', 'Old/Empty', 'custom', 'Old/Empty', 76, '', '');
             INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, date, remote_id, remote_uid, remote_uidvalidity, created_at, updated_at)
             VALUES ('message', 'account', 'child', 'x@example.test', '[]', '2026-01-01', '44', 44, 75, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        repository.rename("parent", "New").await.unwrap();
        assert!(matches!(
            repository.delete("empty").await,
            Err(FolderError::UnverifiedImapFolder { .. })
        ));
        let action = claim_rename(&pool, &queue).await;
        run_rename(&pool, &action, async { Ok(()) }).await.unwrap();
        let message: (String, String, i64, i64, String, i64) = sqlx::query_as(
            "SELECT m.folder_id, m.remote_id, m.remote_uid, m.remote_uidvalidity, f.remote_id, f.uidvalidity
             FROM messages m JOIN folders f ON m.folder_id = f.id WHERE m.id = 'message'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            message,
            ("child".into(), "44".into(), 44, 75, "New/Mail".into(), 75)
        );

        // A crash after the local projection, before queue settlement, skips RENAME.
        queue.requeue(&pool, &action.id).await.unwrap();
        let settled = claim_rename(&pool, &queue).await;
        run_rename(&pool, &settled, unexpected_rename())
            .await
            .unwrap();
        queue.mark_completed(&pool, &action.id).await.unwrap();
        assert!(!repository.delete("empty").await.unwrap());

        // The server can acknowledge before SQLite commits. Keep the attempt
        // recorded if projection fails; the next worker cannot replay RENAME.
        repository.rename("child", "Other").await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_rename BEFORE UPDATE OF remote_id ON folders
             BEGIN SELECT RAISE(ABORT, 'projection unavailable'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let action = claim_rename(&pool, &queue).await;
        assert!(run_rename(&pool, &action, async { Ok(()) }).await.is_err());
        queue.requeue(&pool, &action.id).await.unwrap();
        let retry = claim_rename(&pool, &queue).await;
        assert_eq!(
            run_rename(&pool, &retry, unexpected_rename()).await,
            Err(SyncError::Permanent(
                super::IMAP_FOLDER_RENAME_UNCONFIRMED.into()
            ))
        );
        assert_eq!(
            super::load_folder(&pool, "child")
                .await
                .unwrap()
                .remote_path(),
            "New/Mail"
        );
    }

    #[tokio::test]
    async fn preferred_abuse_folder_prefers_exact_name() {
        let pool = fresh_pool().await;
        let now = chrono::Utc::now().to_rfc3339();
        for (id, name, full_path) in [
            ("abuse-nested", "Inbox", "Inbox/Abuse"),
            ("abuse-exact", "Abuse", "Abuse"),
        ] {
            sqlx::query(
                "INSERT INTO folders
                 (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'custom', ?, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(full_path)
            .bind(full_path)
            .bind(&now)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("folder");
        }

        let queue = SyncQueue::new();
        assert_eq!(
            FolderRepository::new(&pool, &queue)
                .preferred_abuse_folder_id("account")
                .await
                .expect("preferred Abuse folder"),
            Some("abuse-exact".into())
        );
    }

    #[tokio::test]
    async fn validation_and_delete_guards_cross_the_repository_interface() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);

        assert!(matches!(
            repository.create("account", "a/b", None).await,
            Err(FolderError::NameContainsSeparator)
        ));
        let parent = repository
            .create("account", "Projects", None)
            .await
            .expect("parent");
        repository
            .create("account", "Satchel", Some(&parent.full_path))
            .await
            .expect("child");
        assert!(matches!(
            repository.delete(&parent.id).await,
            Err(FolderError::ContainsChildren { count: 1, .. })
        ));
    }

    #[tokio::test]
    async fn delete_guard_uses_the_accounts_hierarchy_separator() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);

        repository
            .create("account", "Existing.Path", None)
            .await
            .expect("separator hint");
        let parent = repository
            .create("account", "Projects", None)
            .await
            .expect("parent");
        let child = repository
            .create("account", "Satchel", Some(&parent.full_path))
            .await
            .expect("child");

        assert_eq!(parent.full_path, "Projects");
        assert_eq!(child.full_path, "Projects.Satchel");
        assert!(matches!(
            repository.delete(&parent.id).await,
            Err(FolderError::ContainsChildren { count: 1, .. })
        ));
    }

    #[tokio::test]
    async fn imap_delete_keeps_the_folder_until_the_confirmed_generation_is_removed() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        let folder = repository
            .create("account", "Projects", None)
            .await
            .unwrap();

        assert!(matches!(
            repository.delete(&folder.id).await,
            Err(FolderError::UnverifiedImapFolder { account_id }) if account_id == "account"
        ));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "only the create has been queued");

        sqlx::query(
            "UPDATE folders SET remote_id = 'INBOX.Projects', uidvalidity = 71 WHERE id = ?",
        )
        .bind(&folder.id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(!repository.delete(&folder.id).await.unwrap());
        assert!(matches!(
            repository.delete(&folder.id).await,
            Err(FolderError::PendingDelete)
        ));
        let payload: String =
            sqlx::query_scalar("SELECT payload FROM sync_queue ORDER BY rowid DESC LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({"kind": "delete_folder", "path": "INBOX.Projects", "uidvalidity": 71})
        );

        super::finish_imap_folder_delete(&pool, "account", "INBOX.Projects", 72)
            .await
            .unwrap();
        assert!(super::load_folder(&pool, &folder.id).await.is_ok());
        super::finish_imap_folder_delete(&pool, "account", "INBOX.Projects", 71)
            .await
            .unwrap();
        assert!(matches!(
            super::load_folder(&pool, &folder.id).await,
            Err(FolderError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_non_imap_folder_does_not_need_an_imap_generation() {
        let pool = fresh_pool().await;
        sqlx::query("UPDATE accounts SET provider = 'gmail' WHERE id = 'account'")
            .execute(&pool)
            .await
            .unwrap();
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);
        let folder = repository
            .create("account", "Projects", None)
            .await
            .unwrap();

        assert!(repository.delete(&folder.id).await.unwrap());
        assert!(matches!(
            super::load_folder(&pool, &folder.id).await,
            Err(FolderError::NotFound)
        ));
        let payload: String =
            sqlx::query_scalar("SELECT payload FROM sync_queue ORDER BY rowid DESC LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
            serde_json::json!({"kind": "delete_folder", "path": "Projects"})
        );
    }

    #[tokio::test]
    async fn a_legacy_or_attempted_imap_delete_cannot_gain_confirmation_from_a_retry() {
        use crate::providers::imap::FOLDER_DELETE_UNVERIFIED;
        use crate::sync::{
            errors::SyncError,
            queue::QueuedAction,
            remote_mutations::{execute_queued_folder_delete, ACTION_REMOTE_MUTATION},
        };
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity,
             created_at, updated_at) VALUES ('f', 'account', 'Projects', 'Projects', 'custom',
             'Projects', 71, '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let unconfirmed = "backend.errors.imapFolderDeleteUnconfirmed";
        for (payload, error) in [
            (
                serde_json::json!({"kind": "delete_folder", "path": "Projects"}),
                FOLDER_DELETE_UNVERIFIED,
            ),
            (
                serde_json::json!({"kind": "delete_folder", "path": "Projects", "uidvalidity": 71,
                    "refusal": unconfirmed}),
                unconfirmed,
            ),
        ] {
            let queued = QueuedAction::new("account".into(), ACTION_REMOTE_MUTATION, payload);
            queue.enqueue(&pool, queued.clone()).await.unwrap();
            for attempt in 0..2 {
                let action = queue.claim_ready(&pool, &queued.id).await.unwrap().unwrap();
                assert_eq!(
                    execute_queued_folder_delete(&pool, &action).await,
                    Err(SyncError::Permanent(error.into()))
                );
                queue
                    .mark_failed_permanent(&pool, &queued.id, error)
                    .await
                    .unwrap();
                if attempt == 0 {
                    assert_eq!(
                        queue.requeue_failed_remote_mutations(&pool).await.unwrap(),
                        1
                    );
                }
            }
            queue.mark_completed(&pool, &queued.id).await.unwrap();
        }
        assert!(super::load_folder(&pool, "f").await.is_ok());
    }

    #[tokio::test]
    async fn rename_collision_does_not_queue_or_change_the_local_folder() {
        let pool = fresh_pool().await;
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);

        let source = repository
            .create("account", "Source", None)
            .await
            .expect("source");
        repository
            .create("account", "Target", None)
            .await
            .expect("target");
        let queued_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .expect("queue count");

        assert!(matches!(
            repository.rename(&source.id, "target").await,
            Err(FolderError::AlreadyExists { path }) if path == "target"
        ));
        let path: String = sqlx::query_scalar("SELECT full_path FROM folders WHERE id = ?")
            .bind(&source.id)
            .fetch_one(&pool)
            .await
            .expect("source path");
        let queued_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .expect("queue count");
        assert_eq!(path, "Source");
        assert_eq!(queued_after, queued_before);
    }

    #[tokio::test]
    async fn a_queue_failure_never_changes_the_local_projection() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::query(
            "CREATE TABLE folders (
                id TEXT PRIMARY KEY,
                account_id TEXT NOT NULL,
                name TEXT NOT NULL,
                full_path TEXT NOT NULL,
                folder_type TEXT NOT NULL,
                remote_id TEXT,
                sync_enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .expect("folders");
        let queue = SyncQueue::new();
        let repository = FolderRepository::new(&pool, &queue);

        assert!(matches!(
            repository.create("account", "Projects", None).await,
            Err(FolderError::Queue(_))
        ));
        let folder_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM folders")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(folder_count, 0);
    }
}
