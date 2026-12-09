use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{
    commands::{error::CommandResult, onboarding::first_working_security},
    providers::{imap::ImapProvider, pop3::Pop3Provider, traits::MailProvider},
};
use satchel_core::{accounts::AccountConfig, providers::security::securities_to_try};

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
    /// Names the setup this test belongs to; see `DiscoverAccountInput`.
    #[serde(default)]
    pub setup_id: Option<String>,
}
satchel_core::impl_redacted_debug!(TestImapConnectionInput { email, setup_id; secret: config });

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
    let pop3 = input.config.get("pop3").is_some();
    if let Some(config) = input.config.get_mut("pop3") {
        let config = config
            .as_object_mut()
            .ok_or("backend.errors.pop3CredentialsRejected")?;
        config.insert("tls".into(), serde_json::Value::Bool(true));
    }
    let block = ["/pop3", "/imap"]
        .into_iter()
        .find(|pointer| input.config.pointer(pointer).is_some())
        .unwrap_or("");
    let server = input.config.pointer(block);
    let field = |name: &str| server.and_then(|server| server.get(name));
    let host = field("host").and_then(|value| value.as_str()).unwrap_or("");
    let port = field("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(if pop3 { 995 } else { 993 });
    let stated = field("security").and_then(|value| serde_json::from_value(value.clone()).ok());

    let (input, setup) = (&input, input.setup_id.as_deref());
    let (_, folders) = first_working_security(
        securities_to_try(host, port, stated),
        |security| async move {
            let mut config = input.config.clone();
            if let (Some(security), Some(server)) = (security, config.pointer_mut(block)) {
                server["security"] = serde_json::json!(security);
            }
            let config = AccountConfig::for_setup(config.to_string(), setup);
            if pop3 {
                let provider = Pop3Provider::from_account_config(&config, &input.email)?;
                provider.verify_credentials().await?;
                return Ok(Vec::new());
            }
            let provider = ImapProvider::from_account_config(&config, &input.email)?;
            provider
                .sync_folders()
                .await
                .map_err(|error| error.to_string())
        },
    )
    .await?;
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
                    "host": "pop.example.test",
                    "port": 110,
                    "tls": false,
                    "username": "fixture",
                    "password": "unused-fixture-secret",
                }
            }),
            setup_id: None,
        };
        let error = test_imap_connection(input).await.unwrap_err();
        assert_eq!(error.key, "backend.errors.pop3PlaintextRejected");
    }
}
