use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{
    commands::error::CommandResult,
    providers::{imap::ImapProvider, pop3::Pop3Provider, traits::MailProvider},
};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sync/"))]
pub struct SyncSummaryDto {
    pub accounts_synced: usize,
    pub accounts_failed: usize,
    pub folders_synced: usize,
    pub messages_synced: usize,
    pub backfill_pending_accounts: usize,
    pub backfill_remaining_messages: usize,
    pub backfill_total_messages: usize,
    pub failures: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sync/", optional_fields = nullable))]
pub struct TestImapConnectionInput {
    pub email: String,
    pub config: serde_json::Value,
}
satchel_core::impl_redacted_debug!(TestImapConnectionInput { email; secret: config });

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sync/"))]
pub struct TestImapConnectionDto {
    pub ok: bool,
    pub folders: usize,
    pub folder_sample: Vec<String>,
}

#[tauri::command]
pub async fn run_imap_sync(
    manual: Option<bool>,
    app: tauri::AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, crate::AppState>,
) -> CommandResult<SyncSummaryDto> {
    let summary = crate::sync::mailbox_sync::sync_mailboxes(
        pool.inner(),
        crate::sync::mailbox_sync::MailboxSyncRequest {
            events: Some(&state.events),
            app: Some(&app),
            accounts: crate::sync::mailbox_sync::AccountSelection::AllActive,
            folders: crate::sync::mailbox_sync::FolderSelection::All,
            // The timers and the resume path leave it out; only a person's
            // sync asks for another login on rejected credentials.
            manual: manual.unwrap_or(false),
        },
    )
    .await?;
    Ok(SyncSummaryDto {
        accounts_synced: summary.accounts_synced,
        accounts_failed: summary.accounts_failed,
        folders_synced: summary.folders_synced,
        messages_synced: summary.messages_synced,
        backfill_pending_accounts: summary.backfill_pending_accounts,
        backfill_remaining_messages: summary.backfill_remaining_messages,
        backfill_total_messages: summary.backfill_total_messages,
        failures: summary.failures,
    })
}

#[tauri::command]
pub async fn test_imap_connection(
    input: TestImapConnectionInput,
) -> CommandResult<TestImapConnectionDto> {
    let mut input = input;
    // Keep the existing wire command stable; a nested POP3 config explicitly
    // selects a direct POP3 probe rather than an IMAP probe or discovery.
    if let Some(config) = input.config.get_mut("pop3") {
        let config = config
            .as_object_mut()
            .ok_or("backend.errors.pop3CredentialsRejected")?;
        config.insert("tls".into(), serde_json::Value::Bool(true));
        let provider = Pop3Provider::from_account_config(&input.config.to_string(), &input.email)?;
        provider.verify_credentials().await?;
        return Ok(TestImapConnectionDto {
            ok: true,
            folders: 0,
            folder_sample: Vec::new(),
        });
    }

    let provider = ImapProvider::from_account_config(&input.config.to_string(), &input.email)?;
    let folders = provider.sync_folders().await?;
    let folder_sample = folders
        .iter()
        .take(5)
        .map(|folder| folder.name.clone())
        .collect::<Vec<_>>();

    Ok(TestImapConnectionDto {
        ok: true,
        folders: folders.len(),
        folder_sample,
    })
}

#[cfg(test)]
mod tests {
    use super::{test_imap_connection, TestImapConnectionInput};

    #[tokio::test]
    async fn a_manual_pop3_probe_refuses_plaintext_even_when_requested_in_the_config() {
        let input = TestImapConnectionInput {
            email: "fixture@example.test".into(),
            config: serde_json::json!({
                "pop3": {
                    "host": "127.0.0.1",
                    "port": 110,
                    "tls": false,
                    "username": "fixture",
                    "password": "unused-fixture-secret",
                }
            }),
        };
        let error = test_imap_connection(input).await.unwrap_err();
        assert_eq!(error.key, "backend.errors.pop3PlaintextRejected");
    }
}
