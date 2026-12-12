use serde::Deserialize;
use sqlx::SqlitePool;

use crate::{
    commands::error::{CommandError, CommandResult},
    db::folders::{Folder, FolderError, FolderRepository},
    AppState,
};

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/folders/", optional_fields = nullable))]
pub struct CreateFolderInput {
    pub account_id: String,
    pub name: String,
    #[serde(default)]
    pub parent_path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/folders/", optional_fields = nullable))]
pub struct RenameFolderInput {
    pub folder_id: String,
    pub new_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/folders/", optional_fields = nullable))]
pub struct DeleteFolderInput {
    pub folder_id: String,
}

impl From<FolderError> for CommandError {
    fn from(error: FolderError) -> Self {
        match error {
            FolderError::NameEmpty => Self::new("backend.errors.folderNameEmpty"),
            FolderError::NameTooLong { max } => {
                Self::new("backend.errors.folderNameTooLong").with_param("max", max)
            }
            FolderError::NameContainsSeparator => {
                Self::new("backend.errors.folderNameContainsSeparator")
            }
            FolderError::NameInvalidCharacters => {
                Self::new("backend.errors.folderNameInvalidCharacters")
            }
            FolderError::PendingMove => Self::new("backend.errors.mailMovePending"),
            FolderError::PendingDelete => Self::new("backend.errors.imapFolderDeletePending"),
            FolderError::UnverifiedImapFolder { .. } => {
                Self::new(satchel_core::providers::imap::FOLDER_DELETE_UNVERIFIED)
            }
            FolderError::NotFound => Self::new("backend.errors.folderNotFound"),
            FolderError::SystemFolderImmutable { name } => {
                Self::new("backend.errors.systemFolderImmutable").with_param("name", name)
            }
            FolderError::AlreadyExists { path } => {
                Self::new("backend.errors.folderExists").with_param("path", path)
            }
            FolderError::ContainsMessages { name, count } => {
                Self::new("backend.errors.folderContainsMessages")
                    .with_param("name", name)
                    .with_param("count", count)
            }
            FolderError::ContainsChildren { name, count } => {
                Self::new("backend.errors.folderContainsChildren")
                    .with_param("name", name)
                    .with_param("count", count)
            }
            other @ (FolderError::Persistence(_) | FolderError::Queue(_)) => {
                Self::unexpected(other)
            }
        }
    }
}

#[tauri::command]
pub async fn create_folder(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: CreateFolderInput,
) -> CommandResult<Folder> {
    FolderRepository::new(pool.inner(), state.queue.as_ref())
        .create(&input.account_id, &input.name, input.parent_path.as_deref())
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn rename_folder(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: RenameFolderInput,
) -> CommandResult<Folder> {
    let folder = FolderRepository::new(pool.inner(), state.queue.as_ref())
        .rename(&input.folder_id, &input.new_name)
        .await?;
    // A rule that moves into it names the folder on the server by name.
    crate::commands::rules::spawn_server_rules_push(pool.inner().clone());
    Ok(folder)
}

#[tauri::command]
pub async fn delete_folder(
    app: tauri::AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: DeleteFolderInput,
) -> CommandResult<()> {
    let result = FolderRepository::new(pool.inner(), state.queue.as_ref())
        .delete(&input.folder_id)
        .await;
    if let Err(FolderError::UnverifiedImapFolder { account_id }) = &result {
        spawn_folder_refresh(pool.inner(), &app, account_id);
    }
    if result? {
        // A rule that moved into it can no longer run on the server.
        crate::commands::rules::spawn_server_rules_push(pool.inner().clone());
        crate::commands::server_rules::request_api_sync_for_rules(
            pool.inner(),
            state.queue.as_ref(),
        )
        .await;
    }
    Ok(())
}

pub(crate) fn spawn_folder_refresh(pool: &SqlitePool, app: &tauri::AppHandle, account_id: &str) {
    use crate::sync::mailbox_sync::{
        sync_mailboxes, AccountSelection, FolderSelection, MailboxSyncRequest,
    };
    use tauri::Manager;

    let pool = pool.clone();
    let app = app.clone();
    let account_id = account_id.to_owned();
    tauri::async_runtime::spawn(async move {
        let events = app.state::<AppState>().events.clone();
        if let Err(error) = sync_mailboxes(
            &pool,
            MailboxSyncRequest {
                events: Some(&events),
                app: Some(&app),
                accounts: AccountSelection::One(&account_id),
                folders: FolderSelection::All,
                manual: false,
            },
        )
        .await
        {
            tracing::warn!(%error, %account_id, "could not refresh folders after IMAP delete");
        }
    });
}
