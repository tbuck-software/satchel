use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use crate::commands::error::{CommandError, CommandResult};
use crate::plugins::registry::{PluginCapability, PluginDisabledReason, PluginTrustLevel};
use crate::plugins::runtime::{enforced_plugin_capabilities, PluginAuditRecord, PluginMetrics};
use crate::AppState;
use satchel_core::db::plugin_permissions::{
    PluginPermissionError, PluginPermissionRepository, PluginPermissionUpsertRequest,
};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/plugins/"))]
pub struct PluginDto {
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub api_version: String,
    pub capabilities: Vec<PluginCapability>,
    pub event_subscriptions: Vec<String>,
    pub ui_slots: Vec<String>,
    pub trust: PluginTrustLevel,
    pub signature: Option<String>,
    pub signature_verified: bool,
    pub manifest_errors: Vec<String>,
    /// Why a plugin with a valid manifest is off; `None` when on or broken.
    pub disabled_by: Option<PluginDisabledReason>,
    pub granted_capabilities: Vec<PluginCapability>,
    /// Capabilities the runtime actually gates a command on. The rest are
    /// manifest declarations with no enforcement behind them yet, and the
    /// settings UI has to say so rather than offer eight equal switches.
    pub enforced_capabilities: Vec<PluginCapability>,
}

/// Held from a stored switch or grant to its publication into the runtime, so
/// concurrent changes cannot leave either one older than the other.
static PLUGIN_UPDATES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Plugin commands touch neither the profile nor the database in a build
/// without the runtime.
fn require_runtime() -> CommandResult<()> {
    if cfg!(all(desktop, feature = "plugins")) {
        Ok(())
    } else {
        Err(CommandError::new("backend.errors.pluginsUnavailable"))
    }
}

/// Opens the folder Satchel loads the user's own plugins from — drop a plugin
/// in and restart, as with editor or game add-ons. Created on first use, so a
/// fresh profile has somewhere to put one.
#[tauri::command]
pub fn open_plugins_folder(app: tauri::AppHandle) -> CommandResult<()> {
    use tauri_plugin_opener::OpenerExt;

    require_runtime()?;
    let unavailable = || CommandError::new("backend.errors.pluginsFolderUnavailable");
    let directory = crate::utils::profile_dir(&app)
        .map_err(|_| unavailable())?
        .join("plugins");
    std::fs::create_dir_all(&directory).map_err(|_| unavailable())?;
    app.opener()
        .open_path(directory.to_string_lossy(), None::<&str>)
        .map_err(|err| {
            tracing::warn!("open plugins folder: {err}");
            unavailable()
        })
}

#[tauri::command]
pub async fn list_plugins(
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<PluginDto>> {
    list_plugins_in(&state.plugin_runtime, pool.inner().as_ref()).await
}

/// Read-only: publishing what was read here could undo a change made meanwhile.
async fn list_plugins_in(
    runtime: &crate::plugins::runtime::PluginRuntime,
    pool: &SqlitePool,
) -> CommandResult<Vec<PluginDto>> {
    require_runtime()?;
    let grants = load_plugin_grants(pool).await?;
    let enforced = enforced_plugin_capabilities();
    Ok(runtime
        .list_plugins()?
        .into_iter()
        .map(|plugin| {
            let granted_capabilities = grants
                .get(&plugin.id)
                .map(|set| set.iter().copied().collect())
                .unwrap_or_default();
            PluginDto {
                id: plugin.id,
                version: plugin.version,
                enabled: plugin.enabled,
                api_version: plugin.api_version,
                capabilities: plugin.capabilities,
                event_subscriptions: plugin.event_subscriptions,
                ui_slots: plugin.ui_slots,
                trust: plugin.trust,
                signature: plugin.signature,
                signature_verified: plugin.signature_verified,
                manifest_errors: plugin.manifest_errors,
                disabled_by: plugin.disabled_by,
                granted_capabilities,
                enforced_capabilities: enforced.clone(),
            }
        })
        .collect())
}

#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/plugins/", optional_fields = nullable))]
pub struct PluginPermissionInput {
    pub plugin_id: String,
    pub capability: PluginCapability,
    pub granted: bool,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/plugins/", optional_fields = nullable))]
pub struct PluginCommandInput {
    pub plugin_id: String,
    pub command: String,
    pub payload: String,
}

#[tauri::command]
pub async fn execute_plugin_command(
    state: tauri::State<'_, AppState>,
    input: PluginCommandInput,
) -> CommandResult<String> {
    require_runtime()?;
    // WASM execution blocks (wasmtime instantiate + run up to the plugin
    // timeout); keep it off the tokio worker threads.
    let runtime = state.plugin_runtime.clone();
    tokio::task::spawn_blocking(move || {
        runtime.execute(&input.plugin_id, &input.command, &input.payload)
    })
    .await
    .map_err(|err| format!("plugin command task failed: {err}"))?
    .map_err(Into::into)
}

#[tauri::command]
pub async fn set_plugin_permission(
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: PluginPermissionInput,
) -> CommandResult<()> {
    set_plugin_permission_in(&state.plugin_runtime, pool.inner(), input).await
}

async fn set_plugin_permission_in(
    runtime: &crate::plugins::runtime::PluginRuntime,
    pool: &SqlitePool,
    input: PluginPermissionInput,
) -> CommandResult<()> {
    require_runtime()?;
    let _update = PLUGIN_UPDATES.lock().await;
    PluginPermissionRepository::new(pool)
        .upsert(PluginPermissionUpsertRequest {
            plugin_id: input.plugin_id,
            capability: input.capability.as_str().to_owned(),
            granted: input.granted,
        })
        .await
        .map_err(CommandError::from)?;
    runtime.set_permission_grants(load_plugin_grants(pool).await?)?;
    Ok(())
}

/// Publishes the stored grants after something else wrote them.
pub async fn reload_plugin_grants(
    runtime: &crate::plugins::runtime::PluginRuntime,
    pool: &SqlitePool,
) -> CommandResult<()> {
    let _update = PLUGIN_UPDATES.lock().await;
    runtime.set_permission_grants(load_plugin_grants(pool).await?)?;
    Ok(())
}

#[derive(Debug, Clone, serde::Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/plugins/", optional_fields = nullable))]
pub struct PluginEnabledInput {
    pub plugin_id: String,
    pub enabled: bool,
}

/// The user's on/off switch. A plugin with manifest errors stays off either way.
#[tauri::command]
pub async fn set_plugin_enabled(
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: PluginEnabledInput,
) -> CommandResult<()> {
    set_plugin_enabled_in(&state.plugin_runtime, pool.inner(), input).await
}

async fn set_plugin_enabled_in(
    runtime: &crate::plugins::runtime::PluginRuntime,
    pool: &SqlitePool,
    input: PluginEnabledInput,
) -> CommandResult<()> {
    require_runtime()?;
    let reason = (!input.enabled).then_some(PluginDisabledReason::User);
    let _update = PLUGIN_UPDATES.lock().await;
    store_plugin_disabled(pool, &input.plugin_id, reason).await?;
    runtime.set_disabled_plugins(load_disabled_plugins(pool).await?)?;
    Ok(())
}

const DISABLED_PLUGINS_KEY: &str = "plugins.disabled";

/// `{"<plugin id>": "user"}` in `app_settings`.
pub async fn load_disabled_plugins(
    pool: &SqlitePool,
) -> Result<HashMap<String, PluginDisabledReason>, CommandError> {
    let stored: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(DISABLED_PLUGINS_KEY)
        .fetch_optional(pool)
        .await
        .map_err(|err| CommandError::from(err.to_string()))?;
    // An unreadable value switches nothing off rather than failing the list.
    Ok(stored
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default())
}

/// Sets or clears one plugin's switch.
async fn store_plugin_disabled(
    pool: &SqlitePool,
    plugin_id: &str,
    reason: Option<PluginDisabledReason>,
) -> Result<(), CommandError> {
    let mut disabled = load_disabled_plugins(pool).await?;
    match reason {
        Some(reason) => disabled.insert(plugin_id.to_string(), reason),
        None => disabled.remove(plugin_id),
    };
    let value =
        serde_json::to_string(&disabled).map_err(|err| CommandError::from(err.to_string()))?;
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(DISABLED_PLUGINS_KEY)
    .bind(value)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .map_err(|err| CommandError::from(err.to_string()))?;
    Ok(())
}

#[tauri::command]
pub async fn list_plugin_audit_log(
    state: tauri::State<'_, AppState>,
) -> CommandResult<Vec<PluginAuditRecord>> {
    require_runtime()?;
    state.plugin_runtime.audit_log().map_err(Into::into)
}

#[tauri::command]
pub async fn list_plugin_metrics(
    state: tauri::State<'_, AppState>,
) -> CommandResult<Vec<PluginMetrics>> {
    require_runtime()?;
    state.plugin_runtime.metrics().map_err(Into::into)
}

pub async fn load_plugin_grants(
    pool: &SqlitePool,
) -> Result<HashMap<String, HashSet<PluginCapability>>, CommandError> {
    let grouped = PluginPermissionRepository::new(pool)
        .list_granted()
        .await
        .map_err(CommandError::from)?;
    let mut grants: HashMap<String, HashSet<PluginCapability>> = HashMap::new();
    for (plugin_id, capabilities) in grouped {
        for capability in capabilities {
            if let Ok(parsed) = PluginCapability::from_str(&capability) {
                grants.entry(plugin_id.clone()).or_default().insert(parsed);
            }
        }
    }
    Ok(grants)
}

impl From<PluginPermissionError> for CommandError {
    fn from(error: PluginPermissionError) -> Self {
        tracing::error!(error = ?error, "plugin permission persistence failed");
        Self::new("backend.errors.pluginPermissionPersistenceFailed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(all(desktop, feature = "plugins")))]
    #[test]
    fn a_build_without_the_runtime_refuses_plugin_commands_with_a_stable_key() {
        let error = crate::plugins::runtime::PluginRuntime::default()
            .execute("satchel-plugin-example", "handle-event", "{}")
            .expect_err("no runtime");
        assert_eq!(
            serde_json::to_value(CommandError::from(error)).expect("command error JSON"),
            serde_json::json!({ "key": "backend.errors.pluginsUnavailable" })
        );
    }

    #[cfg(not(all(desktop, feature = "plugins")))]
    #[tokio::test]
    async fn a_build_without_the_runtime_writes_nothing_to_the_profile() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        let runtime = crate::plugins::runtime::PluginRuntime::default();
        let rows = |table: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let settings_before = rows("app_settings").await;
        let permissions_before = rows("plugin_permissions").await;

        let permission = set_plugin_permission_in(
            &runtime,
            &pool,
            PluginPermissionInput {
                plugin_id: "satchel-plugin-example".into(),
                capability: PluginCapability::ReadThreads,
                granted: true,
            },
        )
        .await;
        let enabled = set_plugin_enabled_in(
            &runtime,
            &pool,
            PluginEnabledInput {
                plugin_id: "satchel-plugin-example".into(),
                enabled: false,
            },
        )
        .await;

        for result in [permission, enabled] {
            let key = serde_json::to_value(result.expect_err("refused")).unwrap();
            assert_eq!(key["key"], "backend.errors.pluginsUnavailable");
        }
        assert_eq!(rows("app_settings").await, settings_before);
        assert_eq!(rows("plugin_permissions").await, permissions_before);
    }

    #[cfg(all(desktop, feature = "plugins"))]
    mod switches {
        use super::*;
        use crate::plugins::runtime::PluginRuntime;

        const EXAMPLE: &str = "satchel-plugin-example";

        async fn migrated_pool() -> SqlitePool {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            sqlx::migrate!("../crates/satchel-core/src/db/migrations")
                .run(&pool)
                .await
                .unwrap();
            pool
        }

        fn example_runtime() -> PluginRuntime {
            let runtime = PluginRuntime::default();
            runtime.register_for_test(EXAMPLE);
            runtime
        }

        /// Past the gate, the fixture fails for want of a component.
        fn execute(runtime: &PluginRuntime) -> String {
            runtime
                .execute(EXAMPLE, "render-slot:sidebar_section", "{}")
                .expect_err("the fixture has no component")
        }

        fn switch(plugin_id: &str, enabled: bool) -> PluginEnabledInput {
            PluginEnabledInput {
                plugin_id: plugin_id.into(),
                enabled,
            }
        }

        #[tokio::test]
        async fn a_plugin_stored_as_switched_off_refuses_to_execute() {
            let pool = migrated_pool().await;
            let runtime = example_runtime();
            assert!(execute(&runtime).contains("no Wasm component"));

            sqlx::query("INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, '')")
                .bind(DISABLED_PLUGINS_KEY)
                .bind(r#"{"satchel-plugin-example":"timeouts"}"#)
                .execute(&pool)
                .await
                .unwrap();
            runtime
                .set_disabled_plugins(load_disabled_plugins(&pool).await.unwrap())
                .unwrap();
            let error = execute(&runtime);
            assert!(error.contains("backend.errors.pluginDisabled"), "{error}");

            set_plugin_enabled_in(&runtime, &pool, switch(EXAMPLE, true))
                .await
                .unwrap();
            assert!(execute(&runtime).contains("no Wasm component"));
        }

        #[tokio::test]
        async fn a_list_that_read_before_a_switch_leaves_the_plugin_off() {
            let pool = migrated_pool().await;
            // What the list read: the profile as it was before the switch.
            let before = migrated_pool().await;
            let runtime = example_runtime();

            set_plugin_enabled_in(&runtime, &pool, switch(EXAMPLE, false))
                .await
                .unwrap();
            let listed = list_plugins_in(&runtime, &before).await.unwrap();

            assert!(!listed[0].enabled);
            let error = execute(&runtime);
            assert!(error.contains("backend.errors.pluginDisabled"), "{error}");
        }

        #[tokio::test]
        async fn concurrent_switches_do_not_overwrite_each_other() {
            let pool = migrated_pool().await;
            let runtime = example_runtime();

            let (first, second) = tokio::join!(
                set_plugin_enabled_in(&runtime, &pool, switch(EXAMPLE, false)),
                set_plugin_enabled_in(&runtime, &pool, switch("satchel-plugin-other", false)),
            );
            first.unwrap();
            second.unwrap();

            assert_eq!(load_disabled_plugins(&pool).await.unwrap().len(), 2);
            let error = execute(&runtime);
            assert!(error.contains("backend.errors.pluginDisabled"), "{error}");
        }
    }

    #[test]
    fn persistence_errors_use_a_stable_key_without_sql_details() {
        let detail = "near SELECT: secret plugin permission SQL";
        let error = CommandError::from(PluginPermissionError::Persistence(sqlx::Error::Protocol(
            detail.into(),
        )));
        let serialized = serde_json::to_value(error).expect("command error JSON");

        assert_eq!(
            serialized,
            serde_json::json!({
                "key": "backend.errors.pluginPermissionPersistenceFailed"
            })
        );
        assert!(!serialized.to_string().contains(detail));
    }
}
