//! Server-side rules over ManageSieve: status, detection, endpoint override,
//! enabling and disabling per IMAP account.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::commands::error::{CommandError, CommandResult};
use satchel_core::db::server_rules::{ServerRulesRepository, ServerRulesState};
use satchel_core::providers::managesieve::SieveTls;
use satchel_core::server_rules::compiler::LocalReason;
use satchel_core::server_rules::remote::{
    self,
    store::{self as api_store, AccountState as ApiState},
    sync::{self as api_sync, AccountContext},
    ApiKind, ForeignRule,
};
use satchel_core::server_rules::service::{self, ServiceError};
use satchel_core::server_rules::ActivationChoice;

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ServerRulesAccountDto {
    pub account_id: String,
    pub display_name: String,
    pub email: String,
    /// `unknown`, `available` or `unavailable`.
    pub availability: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// `starttls` or `tls`.
    pub tls: Option<String>,
    /// Where the endpoint came from: `override`, `autoconfig` or `imap_host`.
    pub source: Option<String>,
    pub host_override: Option<String>,
    pub port_override: Option<u16>,
    pub tls_override: Option<String>,
    /// A server autoconfig names on another domain than the IMAP host; never
    /// logged into until the person accepts it as the override.
    pub suggested_host: Option<String>,
    pub suggested_port: Option<u16>,
    pub suggested_tls: Option<String>,
    pub implementation: Option<String>,
    pub extensions: Vec<String>,
    pub checked_at: Option<String>,
    pub enabled: bool,
    pub server_active: bool,
    /// `direct` or `wrapper`.
    pub activation_mode: Option<String>,
    pub previous_active_script: Option<String>,
    /// Another script is active and a push waits for the person's choice.
    pub consent_script: Option<String>,
    /// Scripts on the server that are not Satchel's, as last listed. Read-only.
    pub scripts: Vec<ServerScriptDto>,
    pub include_available: bool,
    pub vacation_available: bool,
    pub vacation_window_available: bool,
    pub pushed_vacation: bool,
    pub pushed_rule_count: u32,
    pub last_push_at: Option<String>,
    /// A message key.
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ServerScriptDto {
    pub name: String,
    pub active: bool,
    /// `None` when it could not be read.
    pub content: Option<String>,
    /// `content` is only the start of the script.
    pub truncated: bool,
    /// Satchel's active wrapper runs it after Satchel's own rules.
    pub after_satchel: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct LocalReasonDto {
    /// `trigger`, `action`, `condition`, `extension`, `folder` or `invalid`.
    pub kind: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct RulePlacementDto {
    pub rule_id: String,
    pub server_account_ids: Vec<String>,
    pub local_reason: Option<LocalReasonDto>,
    /// Compilable, but the server does not run this version yet.
    pub pending: bool,
    /// Per action, in the rule's order. Empty when no account the rule
    /// applies to has server rules on.
    pub actions: Vec<ActionPlacementDto>,
    /// Provider refusals of this rule, per account.
    pub errors: Vec<RuleServerErrorDto>,
    /// A copy at the provider needs the person (changed there, or unclear
    /// which rule is Satchel's), per account.
    pub conflicts: Vec<RuleConflictDto>,
    /// An enabled Gmail or Outlook account is in the rule's scope, so the
    /// rule can be chosen to run on the server.
    pub api_eligible: bool,
    /// Why the rule cannot run on the server of such an account.
    pub api_unsupported: Option<LocalReasonDto>,
    /// The provider matches the rule on its own terms (Gmail's sender), so
    /// other mail can match than in Satchel: the person confirms that when
    /// choosing it, and the rule says so afterwards.
    pub api_inexact: bool,
    /// The address a rule at a provider may still forward to without being
    /// Satchel's current copy, so Satchel does not forward there.
    pub forward_held: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct RuleConflictDto {
    pub account_id: String,
    /// `drifted`, `driftedForward`, `unresolved` or `unresolvedForward`.
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ActionPlacementDto {
    /// `server`: runs on the server of every account the rule applies to.
    /// `pending`: could, but this version is not verified there yet.
    /// `local`: runs in Satchel only, for `reason`.
    pub state: String,
    pub reason: Option<LocalReasonDto>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ServerRulesOverviewDto {
    pub accounts: Vec<ServerRulesAccountDto>,
    /// Gmail and Outlook accounts, whose rules run on the provider (ADR 0026).
    pub api_accounts: Vec<ApiRulesAccountDto>,
    pub rules: Vec<RulePlacementDto>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct RuleFactDto {
    /// A stable name the UI translates (`from`, `subject`, `archive`, …).
    pub kind: String,
    pub value: Option<String>,
    /// Whether a Satchel rule can say the same.
    pub mappable: bool,
}

/// A rule on the provider that Satchel did not create. Read-only.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ForeignRuleDto {
    pub remote_id: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub conditions: Vec<RuleFactDto>,
    pub actions: Vec<RuleFactDto>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ApiRulesAccountDto {
    pub account_id: String,
    pub display_name: String,
    pub email: String,
    /// `gmail` or `outlook`.
    pub provider: String,
    pub enabled: bool,
    /// A change is queued or running.
    pub syncing: bool,
    pub synced_rule_count: u32,
    pub last_sync_at: Option<String>,
    /// A message key. `backend.errors.serverRules.scopeMissing` means the
    /// account has to grant the permission again.
    pub last_error: Option<String>,
    /// Turned off, but the provider has not confirmed that every copy is
    /// gone.
    pub cleanup_pending: bool,
    /// Gmail only: the person confirmed that Gmail matches `from` on its own
    /// terms. Nothing is uploaded to the account before.
    pub gmail_matching_acknowledged: bool,
    /// Copies that need the person: changed at the provider, or unclear.
    pub conflicts: Vec<ApiRuleConflictDto>,
    pub foreign_rules: Vec<ForeignRuleDto>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct ApiRuleConflictDto {
    pub rule_id: String,
    /// The local rule's name; `None` when it is gone.
    pub rule_name: Option<String>,
    /// `drifted`, `unresolved`, or `unresolvedForward` (it may forward, so
    /// it cannot be retried).
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/")
)]
pub struct RuleServerErrorDto {
    pub account_id: String,
    /// A message key.
    pub message_key: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/", optional_fields = nullable)
)]
pub struct ServerRulesEndpointInput {
    pub account_id: String,
    /// Empty or missing clears the override.
    pub host: Option<String>,
    pub port: Option<u16>,
    /// `starttls` or `tls`.
    pub tls: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_rules/", optional_fields = nullable)
)]
pub struct EnableServerRulesInput {
    pub account_id: String,
    /// `ask` never takes over another active script; `wrapper` and
    /// `replace` are the person's explicit answer to that question.
    pub choice: String,
    /// The active script the person saw when choosing. If another one is
    /// active by now, the push stops and asks again.
    #[serde(default)]
    pub expected_active: Option<String>,
}

fn account_dto(
    state: ServerRulesState,
    display_name: String,
    email: String,
) -> ServerRulesAccountDto {
    let has = |name: &str| state.extensions.iter().any(|ext| ext == name);
    let endpoint = state.override_endpoint().or_else(|| state.detected.clone());
    ServerRulesAccountDto {
        include_available: has("include"),
        vacation_available: has("vacation"),
        vacation_window_available: has("date") && has("relational"),
        account_id: state.account_id.clone(),
        display_name,
        email,
        availability: state.availability.clone(),
        host: endpoint.as_ref().map(|endpoint| endpoint.host.clone()),
        port: endpoint.as_ref().map(|endpoint| endpoint.port),
        tls: endpoint
            .as_ref()
            .map(|endpoint| endpoint.tls.as_str().to_string()),
        source: if state.host_override.is_some() {
            Some("override".to_string())
        } else {
            state.detected_source.clone()
        },
        host_override: state.host_override.clone(),
        port_override: state.port_override,
        tls_override: state.tls_override.map(|tls| tls.as_str().to_string()),
        suggested_host: state
            .suggested
            .as_ref()
            .map(|endpoint| endpoint.host.clone()),
        suggested_port: state.suggested.as_ref().map(|endpoint| endpoint.port),
        suggested_tls: state
            .suggested
            .as_ref()
            .map(|endpoint| endpoint.tls.as_str().to_string()),
        implementation: state.implementation.clone(),
        extensions: state.extensions.clone(),
        checked_at: state.checked_at.clone(),
        enabled: state.enabled,
        server_active: state.server_active,
        activation_mode: state.activation_mode.clone(),
        previous_active_script: state.previous_active_script.clone(),
        consent_script: state.consent_script.clone(),
        scripts: state
            .foreign_scripts
            .into_iter()
            .map(|script| ServerScriptDto {
                name: script.name,
                active: script.active,
                content: script.content,
                truncated: script.truncated,
                after_satchel: script.after_satchel,
            })
            .collect(),
        pushed_vacation: state.pushed_vacation,
        pushed_rule_count: u32::try_from(state.pushed_rules.len()).unwrap_or(u32::MAX),
        last_push_at: state.last_push_at.clone(),
        last_error: state.last_error.clone(),
    }
}

fn reason_dto(reason: LocalReason) -> LocalReasonDto {
    let (kind, detail) = match reason {
        LocalReason::Trigger => ("trigger", None),
        LocalReason::Action(detail) => ("action", Some(detail)),
        LocalReason::Condition(detail) => ("condition", Some(detail)),
        LocalReason::Extension(detail) => ("extension", Some(detail)),
        LocalReason::Folder => ("folder", None),
        LocalReason::Invalid => ("invalid", None),
    };
    LocalReasonDto {
        kind: kind.to_string(),
        detail,
    }
}

fn service_error(error: ServiceError) -> CommandError {
    tracing::warn!(%error, "server rules command failed");
    CommandError::new(error.message_key())
}

fn db_error(error: sqlx::Error) -> CommandError {
    service_error(ServiceError::Db(error))
}

pub async fn overview(pool: &SqlitePool) -> Result<ServerRulesOverviewDto, CommandError> {
    let imap_accounts: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(label, display_name), email FROM accounts
         WHERE provider = 'imap' ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    let stored = ServerRulesRepository::new(pool)
        .list()
        .await
        .map_err(db_error)?;
    let states: Vec<ServerRulesState> = imap_accounts
        .iter()
        .map(|(id, _, _)| {
            stored
                .iter()
                .find(|state| &state.account_id == id)
                .cloned()
                .unwrap_or_else(|| ServerRulesState::empty(id))
        })
        .collect();
    let rules = service::load_rules(pool).await.map_err(db_error)?;
    let mut folders = std::collections::BTreeMap::new();
    for state in states.iter().filter(|state| state.enabled) {
        folders.insert(
            state.account_id.clone(),
            service::load_folders(pool, &state.account_id)
                .await
                .map_err(db_error)?,
        );
    }
    let api = api_overview(pool, &rules).await?;
    let mut errors = api.errors;
    let mut conflicts = api.conflicts;
    let mut held = api.held;
    let facts: std::collections::HashMap<String, (bool, Option<LocalReasonDto>, bool)> = api
        .placements
        .iter()
        .map(|placed| {
            (
                placed.placement.rule_id.clone(),
                (
                    placed.eligible,
                    placed.unsupported.clone().map(reason_dto),
                    placed.inexact,
                ),
            )
        })
        .collect();
    let sieve = service::placements(&rules, &states, &folders);
    let placements = remote::sync::merge_placements(
        sieve,
        api.placements
            .into_iter()
            .map(|placed| placed.placement)
            .collect(),
    )
    .into_iter()
    .map(|placement| {
        let (api_eligible, api_unsupported, api_inexact) =
            facts.get(&placement.rule_id).cloned().unwrap_or_default();
        RulePlacementDto {
            errors: errors.remove(&placement.rule_id).unwrap_or_default(),
            conflicts: conflicts.remove(&placement.rule_id).unwrap_or_default(),
            api_eligible,
            api_unsupported,
            api_inexact,
            forward_held: held.remove(&placement.rule_id),
            rule_id: placement.rule_id,
            server_account_ids: placement.server_account_ids,
            local_reason: placement.local_reason.map(reason_dto),
            pending: placement.pending,
            actions: placement
                .actions
                .into_iter()
                .map(|action| match action {
                    service::ActionPlacement::Server => ActionPlacementDto {
                        state: "server".into(),
                        reason: None,
                    },
                    service::ActionPlacement::Pending => ActionPlacementDto {
                        state: "pending".into(),
                        reason: None,
                    },
                    service::ActionPlacement::Local(reason) => ActionPlacementDto {
                        state: "local".into(),
                        reason: Some(reason_dto(reason)),
                    },
                })
                .collect(),
        }
    })
    .collect();
    Ok(ServerRulesOverviewDto {
        api_accounts: api.accounts,
        accounts: states
            .into_iter()
            .zip(imap_accounts)
            .map(|(state, (_, display_name, email))| account_dto(state, display_name, email))
            .collect(),
        rules: placements,
    })
}

#[tauri::command]
pub async fn get_server_rules_overview(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<ServerRulesOverviewDto> {
    overview(pool.inner().as_ref()).await
}

async fn account_email(pool: &SqlitePool, account_id: &str) -> Result<String, CommandError> {
    sqlx::query_scalar::<_, String>("SELECT email FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .map_err(db_error)?
        .ok_or_else(|| CommandError::new("backend.errors.accountNotFound"))
}

/// Probe the account's servers for ManageSieve: the override if set, else
/// what the domain's autoconfig advertises, else the IMAP host on 4190.
#[tauri::command]
pub async fn detect_server_rules(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ServerRulesOverviewDto> {
    let pool = pool.inner();
    let state = ServerRulesRepository::new(pool)
        .get_or_empty(&account_id)
        .await
        .map_err(db_error)?;
    let autoconfig = if state.host_override.is_some() {
        Vec::new()
    } else {
        let email = account_email(pool, &account_id).await?;
        crate::commands::onboarding::managesieve_autoconfig(&email).await
    };
    service::detect(pool, &account_id, &autoconfig)
        .await
        .map_err(service_error)?;
    overview(pool).await
}

#[tauri::command]
pub async fn set_server_rules_endpoint(
    pool: tauri::State<'_, SqlitePool>,
    input: ServerRulesEndpointInput,
) -> CommandResult<ServerRulesOverviewDto> {
    let host = input
        .host
        .map(|host| host.trim().to_string())
        .filter(|host| !host.is_empty());
    if let Some(host) = host.as_deref() {
        let plausible = host.len() <= 253
            && host
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'));
        if !plausible {
            return Err(CommandError::new("backend.errors.serverRules.invalidHost"));
        }
    }
    if input.port == Some(0) {
        return Err(CommandError::new("backend.errors.serverRules.invalidPort"));
    }
    let tls = match input.tls.as_deref() {
        None | Some("") => None,
        Some(value) => Some(
            SieveTls::parse(value)
                .ok_or_else(|| CommandError::new("backend.errors.serverRules.invalidTls"))?,
        ),
    };
    service::set_override(pool.inner(), &input.account_id, host, input.port, tls)
        .await
        .map_err(service_error)?;
    overview(pool.inner()).await
}

/// Turn server rules on (or push again). A push that finds another active
/// script stops and reports it in `consent_script`, unless `choice` already
/// answers the question.
#[tauri::command]
pub async fn enable_server_rules(
    pool: tauri::State<'_, SqlitePool>,
    input: EnableServerRulesInput,
) -> CommandResult<ServerRulesOverviewDto> {
    let choice = match input.choice.as_str() {
        "ask" => ActivationChoice::Ask,
        "wrapper" => ActivationChoice::Wrapper,
        "replace" => ActivationChoice::Replace,
        _ => {
            return Err(CommandError::new(
                "backend.errors.serverRules.invalidChoice",
            ))
        }
    };
    service::push_account(
        pool.inner(),
        &input.account_id,
        choice,
        input.expected_active.as_deref(),
    )
    .await
    .map_err(service_error)?;
    overview(pool.inner()).await
}

/// Turn server rules off. With `force`, the server is not contacted (it is
/// gone, or refuses the account): the record is cleared and retries stop,
/// while Satchel's scripts stay on that server. The UI asks first.
#[tauri::command]
pub async fn disable_server_rules(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    force: Option<bool>,
) -> CommandResult<ServerRulesOverviewDto> {
    service::disable(pool.inner(), &account_id, force.unwrap_or(false))
        .await
        .map_err(service_error)?;
    overview(pool.inner()).await
}

/// Retries pushes that did not land: an account with server rules on whose
/// script is not verified active (server down, the app quit mid-push). Shortly
/// after start, then every half hour. Accounts waiting for the person's choice
/// stay waiting.
pub fn spawn_retry_worker(pool: SqlitePool) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(45)).await;
        loop {
            service::push_pending_accounts(&pool).await;
            tokio::time::sleep(std::time::Duration::from_secs(30 * 60)).await;
        }
    });
}

/// The vacation reply of an IMAP account rides in its Satchel script. With
/// server rules off there is nowhere to put it; the settings page says so.
pub async fn push_vacation(
    pool: &SqlitePool,
    account_id: &str,
    wanted: bool,
) -> Result<(), CommandError> {
    let state = ServerRulesRepository::new(pool)
        .get(account_id)
        .await
        .map_err(db_error)?;
    if !state.as_ref().is_some_and(|state| state.enabled) {
        return Ok(());
    }
    let state = service::refresh_account(pool, account_id, |_| true)
        .await
        .map_err(service_error)?;
    // Turned off while this waited for its turn.
    if !state.enabled {
        return Ok(());
    }
    if state.consent_script.is_some() {
        return Err(CommandError::new(
            "backend.errors.serverRules.consentNeeded",
        ));
    }
    if wanted && !state.pushed_vacation {
        return Err(CommandError::new(
            "backend.errors.serverRules.vacationUnsupported",
        ));
    }
    Ok(())
}

struct ApiOverview {
    accounts: Vec<ApiRulesAccountDto>,
    placements: Vec<api_sync::ApiRulePlacement>,
    errors: std::collections::HashMap<String, Vec<RuleServerErrorDto>>,
    conflicts: std::collections::HashMap<String, Vec<RuleConflictDto>>,
    /// Rule id -> the address of a forward that may still run at a provider.
    held: std::collections::HashMap<String, String>,
}

fn foreign_dto(rule: ForeignRule) -> ForeignRuleDto {
    let facts = |facts: Vec<remote::Fact>| {
        facts
            .into_iter()
            .map(|fact| RuleFactDto {
                kind: fact.kind,
                value: fact.value,
                mappable: fact.mappable,
            })
            .collect()
    };
    ForeignRuleDto {
        remote_id: rule.remote_id,
        name: rule.name,
        enabled: rule.enabled,
        conditions: facts(rule.conditions),
        actions: facts(rule.actions),
    }
}

/// Forwards that may run at a provider through something other than the copy
/// Satchel manages: those hold the local forward back for as long.
fn held_forwards(
    rules: &[satchel_core::server_rules::compiler::RuleSpec],
    links: &[api_store::Link],
    open: &[(String, api_store::ProviderForward)],
) -> std::collections::HashMap<String, String> {
    open.iter()
        .filter(|(account_id, record)| {
            let link = links
                .iter()
                .find(|link| &link.account_id == account_id && link.rule_id == record.rule_id);
            match link {
                // Satchel's own copy.
                Some(link) if link.remote_id.is_some() && link.remote_id == record.remote_id => {
                    false
                }
                // A create on its way.
                Some(link) if link.has_attempt() && link.conflict.is_none() => {
                    record.remote_id.is_some()
                }
                _ => true,
            }
        })
        .filter_map(|(_, record)| {
            let rule = rules.iter().find(|rule| rule.id == record.rule_id)?;
            let to = api_sync::forward_target(rule)?;
            (satchel_core::rules::destination_key(&to)
                == satchel_core::rules::destination_key(&record.to_address))
            .then(|| (rule.id.clone(), to))
        })
        .collect()
}

/// Gmail and Outlook accounts with what their last sync found, and where each
/// rule runs on them.
async fn api_overview(
    pool: &SqlitePool,
    rules: &[satchel_core::server_rules::compiler::RuleSpec],
) -> Result<ApiOverview, CommandError> {
    let accounts: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(label, display_name), email, provider FROM accounts
         WHERE lower(provider) IN ('gmail', 'outlook') ORDER BY created_at, id",
    )
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    let links = api_store::all_links(pool).await.map_err(db_error)?;
    let open = api_store::all_open_forwards(pool).await.map_err(db_error)?;
    let opted = api_store::opted_in_rule_ids(pool).await.map_err(db_error)?;
    let unconfirmed = api_store::unconfirmed_forward_rule_ids(pool)
        .await
        .map_err(db_error)?;
    let names: std::collections::HashMap<&str, &str> = rules
        .iter()
        .map(|rule| (rule.id.as_str(), rule.name.as_str()))
        .collect();
    let mut contexts = Vec::new();
    let mut dtos = Vec::new();
    let mut errors: std::collections::HashMap<String, Vec<RuleServerErrorDto>> = Default::default();
    let mut conflicts: std::collections::HashMap<String, Vec<RuleConflictDto>> = Default::default();
    for (id, display_name, email, provider) in accounts {
        let Some(kind) = ApiKind::for_provider(&provider) else {
            continue;
        };
        let state = api_store::get_account(pool, &id)
            .await
            .map_err(db_error)?
            .unwrap_or_else(|| ApiState::empty(&id));
        let account_links: Vec<_> = links
            .iter()
            .filter(|link| link.account_id == id)
            .cloned()
            .collect();
        let mut account_conflicts = Vec::new();
        for link in &account_links {
            if let Some(key) = &link.last_error {
                errors
                    .entry(link.rule_id.clone())
                    .or_default()
                    .push(RuleServerErrorDto {
                        account_id: id.clone(),
                        message_key: key.clone(),
                    });
            }
            if let Some(conflict) = &link.conflict {
                // A restore the person asked for is on its way, not a conflict.
                let may_forward = open.iter().any(|(account_id, record)| {
                    account_id == &id
                        && record.rule_id == link.rule_id
                        && record.remote_id.is_none()
                });
                // A forward that may still run there makes either kind urgent.
                let forwarding = open.iter().any(|(account_id, record)| {
                    account_id == &id && record.rule_id == link.rule_id
                });
                let kind = if conflict == api_store::CONFLICT_UNRESOLVED {
                    if may_forward {
                        "unresolvedForward"
                    } else {
                        "unresolved"
                    }
                } else if forwarding {
                    "driftedForward"
                } else {
                    "drifted"
                };
                if !matches!(
                    conflict.as_str(),
                    api_store::CONFLICT_RESTORE | api_store::CONFLICT_RELEASED
                ) {
                    conflicts
                        .entry(link.rule_id.clone())
                        .or_default()
                        .push(RuleConflictDto {
                            account_id: id.clone(),
                            kind: kind.into(),
                        });
                    account_conflicts.push(ApiRuleConflictDto {
                        rule_id: link.rule_id.clone(),
                        rule_name: names
                            .get(link.rule_id.as_str())
                            .map(|name| name.to_string()),
                        kind: kind.into(),
                    });
                }
            }
        }
        let folders = if state.enabled {
            api_sync::load_folders(pool, &id).await.map_err(db_error)?
        } else {
            Default::default()
        };
        dtos.push(ApiRulesAccountDto {
            account_id: id.clone(),
            display_name,
            email,
            provider: provider.to_ascii_lowercase(),
            enabled: state.enabled,
            syncing: state.synced_generation < state.generation,
            synced_rule_count: u32::try_from(
                account_links
                    .iter()
                    .filter(|link| link.remote_id.is_some() && link.conflict.is_none())
                    .count(),
            )
            .unwrap_or(u32::MAX),
            last_sync_at: state.last_sync_at.clone(),
            last_error: state.last_error.clone(),
            cleanup_pending: !state.enabled && account_links.iter().any(|link| link.holds_copy()),
            gmail_matching_acknowledged: state.gmail_matching_ack_at.is_some(),
            conflicts: account_conflicts,
            foreign_rules: state
                .foreign_rules
                .iter()
                .cloned()
                .map(foreign_dto)
                .collect(),
        });
        contexts.push(AccountContext {
            state,
            kind,
            folders,
            links: account_links,
        });
    }
    Ok(ApiOverview {
        accounts: dtos,
        placements: api_sync::placements(rules, &opted, &unconfirmed, &contexts),
        errors,
        conflicts,
        held: held_forwards(rules, &links, &open),
    })
}

async fn require_api_account(pool: &SqlitePool, account_id: &str) -> Result<(), CommandError> {
    let provider: Option<String> =
        sqlx::query_scalar("SELECT provider FROM accounts WHERE id = ? AND is_active = 1")
            .bind(account_id)
            .fetch_optional(pool)
            .await
            .map_err(db_error)?;
    match provider.as_deref().and_then(ApiKind::for_provider) {
        Some(_) => Ok(()),
        None if provider.is_none() => Err(CommandError::new("backend.errors.accountNotFound")),
        None => Err(CommandError::new("backend.errors.serverRules.unsupported")),
    }
}

/// A Gmail account that was not asked yet, and has rules the person chose to
/// run there: turning it on would upload them.
async fn gmail_needs_consent(pool: &SqlitePool, account_id: &str) -> Result<bool, CommandError> {
    let gmail: Option<String> = sqlx::query_scalar(
        "SELECT provider FROM accounts WHERE id = ? AND lower(provider) = 'gmail'",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(db_error)?;
    if gmail.is_none() {
        return Ok(false);
    }
    let acknowledged = api_store::get_account(pool, account_id)
        .await
        .map_err(db_error)?
        .is_some_and(|state| state.gmail_matching_ack_at.is_some());
    if acknowledged {
        return Ok(false);
    }
    let opted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM rules WHERE run_on_server = 1 AND is_active = 1
           AND (account_id IS NULL OR account_id = ?)",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(db_error)?;
    Ok(opted > 0)
}

async fn request_api_sync(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    account_id: &str,
    enabled: Option<bool>,
) -> CommandResult<ServerRulesOverviewDto> {
    require_api_account(pool, account_id).await?;
    if enabled == Some(true) && gmail_needs_consent(pool, account_id).await? {
        return Err(CommandError::new(
            "backend.errors.serverRules.gmailMatchingUnconfirmed",
        ));
    }
    api_store::request_sync(pool, queue, account_id, enabled)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "server rules sync could not be queued");
            CommandError::new("backend.errors.serverRules.persistence")
        })?;
    overview(pool).await
}

/// Run the person's rules on the Gmail or Outlook account's server. The
/// account needs the extra permission first (the UI asks for it); a sync
/// that finds it missing says so in `last_error`.
#[tauri::command]
pub async fn enable_api_server_rules(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ServerRulesOverviewDto> {
    request_api_sync(pool.inner(), &state.queue, &account_id, Some(true)).await
}

/// The person confirmed that Gmail matches `from` on its own terms for this
/// account. Until then nothing is uploaded to it.
#[tauri::command]
pub async fn acknowledge_gmail_matching(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ServerRulesOverviewDto> {
    require_api_account(pool.inner(), &account_id).await?;
    api_store::acknowledge_gmail_matching(pool.inner(), &account_id)
        .await
        .map_err(db_error)?;
    overview(pool.inner()).await
}

/// Stop running rules on the provider: Satchel's copies are removed, rules
/// the provider holds otherwise stay.
#[tauri::command]
pub async fn disable_api_server_rules(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ServerRulesOverviewDto> {
    request_api_sync(pool.inner(), &state.queue, &account_id, Some(false)).await
}

/// Sync again now: after a failure, or to look at the provider's rules anew.
#[tauri::command]
pub async fn sync_api_server_rules(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ServerRulesOverviewDto> {
    let mut conn = pool.inner().acquire().await.map_err(db_error)?;
    api_store::clear_forward_refusals(&mut conn, Some(&account_id), None)
        .await
        .map_err(db_error)?;
    drop(conn);
    request_api_sync(pool.inner(), &state.queue, &account_id, None).await
}

/// A sign-in was renewed: an account that was waiting for it to remove
/// copies (or to carry out a change) picks that up again, whatever state the
/// person asked for.
pub async fn resume_after_reauth(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    account_id: &str,
) {
    let waiting = match pool.acquire().await {
        Ok(mut conn) => api_store::accounts_to_sync(&mut conn)
            .await
            .map(|accounts| accounts.iter().any(|id| id == account_id))
            .unwrap_or(false),
        Err(_) => false,
    };
    if waiting {
        if let Err(error) = api_store::request_sync(pool, queue, account_id, None).await {
            tracing::warn!(%error, "server rules sync could not be queued after sign-in");
        }
    }
}

/// Decide about a copy that needs the person: `restore` puts Satchel's
/// version back, `release` stops managing it and leaves the rule at the
/// provider as it is, `retry` forgets a create whose answer was lost and
/// makes the copy anew.
#[tauri::command]
pub async fn resolve_api_server_rule(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    rule_id: String,
    resolution: String,
) -> CommandResult<ServerRulesOverviewDto> {
    let resolution = match resolution.as_str() {
        "restore" => api_store::Resolution::Restore,
        "release" => api_store::Resolution::Release,
        "retry" => api_store::Resolution::Retry,
        _ => return Err(CommandError::new("backend.errors.serverRules.noConflict")),
    };
    require_api_account(pool.inner(), &account_id).await?;
    let found = api_store::resolve_conflict(
        pool.inner(),
        &state.queue,
        &account_id,
        &rule_id,
        resolution,
    )
    .await
    .map_err(|error| {
        tracing::warn!(%error, "server rules resolution could not be queued");
        CommandError::new("backend.errors.serverRules.persistence")
    })?;
    if !found {
        return Err(CommandError::new("backend.errors.serverRules.noConflict"));
    }
    overview(pool.inner()).await
}

/// The person confirmed that this forward of the rule may run at the
/// provider, where Satchel's hourly limit does not apply.
#[tauri::command]
pub async fn confirm_server_forward(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    rule_id: String,
    forward: String,
) -> CommandResult<ServerRulesOverviewDto> {
    let pool = pool.inner();
    let mut conn = pool.acquire().await.map_err(db_error)?;
    let confirmed = api_store::confirm_server_forward(&mut conn, &rule_id, &forward)
        .await
        .map_err(db_error)?;
    if confirmed {
        api_store::clear_forward_refusals(&mut conn, None, Some(&rule_id))
            .await
            .map_err(db_error)?;
    }
    drop(conn);
    if !confirmed {
        return Err(CommandError::new(
            "backend.errors.serverRules.forwardChanged",
        ));
    }
    request_api_sync_for_rules(pool, &state.queue).await;
    overview(pool).await
}

/// Rules changed: every account with server rules on syncs.
pub async fn request_api_sync_for_rules(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
) {
    if let Err(error) = api_store::request_sync_for_changed_rules(pool, queue).await {
        tracing::warn!(%error, "server rules sync could not be queued");
    }
}

/// Shortly after start, then every six hours: look at the providers' rules
/// again, so a copy removed elsewhere comes back and the list of other rules
/// stays current. An account whose provider forwards is looked at every ten
/// minutes: a forward removed there is Satchel's to send again. Queued like
/// any change.
pub fn spawn_api_rules_worker(
    pool: SqlitePool,
    queue: std::sync::Arc<satchel_core::sync::queue::SyncQueue>,
) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        for tick in (0..36u32).cycle() {
            if tick == 0 {
                request_api_sync_for_rules(&pool, &queue).await;
            } else {
                let forwarding = api_store::accounts_with_open_forwards(&pool)
                    .await
                    .unwrap_or_default();
                for account in forwarding {
                    if let Err(error) = api_store::request_sync(&pool, &queue, &account, None).await
                    {
                        tracing::warn!(%error, "server rules sync could not be queued");
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(10 * 60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_dto_reports_override_and_extension_flags() {
        let mut state = ServerRulesState::empty("acc");
        state.host_override = Some("sieve.example.com".into());
        state.extensions = vec!["include".into(), "vacation".into(), "date".into()];
        state.pushed_rules.insert("rule-1".into(), "f".into());
        let dto = account_dto(state, "Work".into(), "me@example.com".into());
        assert_eq!(dto.host.as_deref(), Some("sieve.example.com"));
        assert_eq!(dto.port, Some(4190));
        assert_eq!(dto.tls.as_deref(), Some("starttls"));
        assert_eq!(dto.source.as_deref(), Some("override"));
        assert!(dto.include_available && dto.vacation_available);
        assert!(!dto.vacation_window_available, "relational missing");
        assert_eq!(dto.pushed_rule_count, 1);
    }

    #[test]
    fn errors_are_message_keys() {
        let error = service_error(ServiceError::NotConfigured);
        assert_eq!(error.key, "backend.errors.serverRules.notConfigured");
    }
}
