use chrono::{DateTime, Utc};
use satchel_core::db::{
    accounts::{AccountRepository, OAuthAccountConnection, OAuthAccountStatus},
    oauth::{
        NewOAuthFlowSession, OAuthFlowError, OAuthFlowProgress, OAuthFlowRepository,
        OAuthFlowSession, OAuthFlowStatus, PermissionStep,
    },
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

use crate::{
    commands::error::{CommandError, CommandResult},
    utils::oauth,
    AppState,
};

/// The default callback transport. Explicit loopback registrations also need
/// a listener on mobile; other mobile flows use the registered deep link.
#[cfg(desktop)]
const CALLBACK_PLATFORM: oauth::OAuthPlatform = oauth::OAuthPlatform::Desktop;
#[cfg(mobile)]
const CALLBACK_PLATFORM: oauth::OAuthPlatform = oauth::OAuthPlatform::Mobile;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/", optional_fields = nullable))]
pub struct StartOAuthInput {
    pub account_id: String,
    pub provider: String,
    pub purpose: Option<String>,
    /// Several optional permissions in one consent; each may be declined.
    pub purposes: Option<Vec<String>>,
    /// Everything that was put to the user, ticked or not.
    pub offered: Option<Vec<String>>,
    /// The setup wizard asks, and wants the outcome back after a restart.
    pub wizard_step: Option<bool>,
    /// The setup wizard created this account for the sign-in.
    pub created_account: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/"))]
pub struct StartOAuthResponse {
    pub authorization_url: String,
    pub state: String,
    pub expires_at: String,
    pub browser_opened: bool,
    pub browser_error: Option<String>,
}

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/", optional_fields = nullable))]
pub struct CompleteOAuthInput {
    pub state: String,
    pub code: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/", optional_fields = nullable))]
pub struct PollOAuthInput {
    pub state: String,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/", optional_fields = nullable))]
pub struct AbortOAuthInput {
    pub state: String,
    /// The provider's `error` code, when a callback carried one.
    pub error: Option<String>,
}

/// A flow a restarted app could still finish.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/"))]
pub struct OpenOAuthFlow {
    pub state: String,
    pub account_id: String,
    pub provider: String,
    pub created_at: String,
    pub expires_at: String,
    pub created_account: bool,
    /// An optional consent, not a sign-in the wizard could resume.
    pub permission_step: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/"))]
pub struct OAuthStatus {
    pub account_id: String,
    pub provider: String,
    pub connected: bool,
    pub has_refresh_token: bool,
    pub expires_at: Option<String>,
    pub granted_scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/"))]
pub struct OAuthFlowPollResponse {
    pub status: String,
    pub result: Option<OAuthStatus>,
    pub error: Option<String>,
}

/// An optional consent of the setup wizard whose outcome it still has to show.
/// The outcome itself comes from polling `state`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/oauth/"))]
pub struct PendingPermissionStep {
    pub state: String,
    pub account_id: String,
    pub selected: Vec<String>,
    pub offered: Vec<String>,
}

impl From<OAuthAccountStatus> for OAuthStatus {
    fn from(status: OAuthAccountStatus) -> Self {
        Self {
            account_id: status.account_id,
            provider: status.provider,
            connected: status.connected,
            has_refresh_token: status.has_refresh_token,
            expires_at: status.expires_at,
            granted_scopes: status.granted_scopes,
        }
    }
}

impl From<OAuthFlowStatus> for OpenOAuthFlow {
    fn from(status: OAuthFlowStatus) -> Self {
        Self {
            state: status.state,
            account_id: status.account_id,
            provider: status.provider,
            created_at: status.created_at.to_rfc3339(),
            expires_at: status.expires_at.to_rfc3339(),
            created_account: status.created_account,
            permission_step: status.permission_step.is_some(),
        }
    }
}

#[derive(Default)]
struct OAuthCallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[tauri::command]
pub async fn start_oauth_flow(
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: StartOAuthInput,
) -> CommandResult<StartOAuthResponse> {
    let provider = oauth::OAuthProvider::parse(&input.provider)
        .map_err(|error| oauth_configuration_error("unsupported OAuth provider", error))?;
    let mut provider_config = provider
        .load_config()
        .map_err(|error| oauth_configuration_error("could not load OAuth provider", error))?;
    let (purpose, optional) = requested_purposes(
        provider,
        input.purpose.as_deref(),
        input.purposes.as_deref().unwrap_or_default(),
    )?;
    if !AccountRepository::new(pool.inner())
        .exists(&input.account_id)
        .await
        .map_err(CommandError::from)?
    {
        return Err(CommandError::new("backend.errors.accountNotFound"));
    }

    let account_config = AccountRepository::new(pool.inner())
        .load_provider_config(&input.account_id)
        .await
        .map_err(CommandError::from)?;
    let previous = account_config
        .as_ref()
        .and_then(|account| oauth::load_stored_oauth(&account.config).ok());
    let permission_step = permission_step(
        provider,
        &optional,
        input.offered.as_deref().unwrap_or_default(),
        input.wizard_step.unwrap_or(false),
    )?;
    let mut wanted = optional.clone();
    wanted.push(purpose);
    match provider {
        oauth::OAuthProvider::Gmail => {
            oauth::configure_google_grants(&mut provider_config, &wanted, previous.as_ref());
        }
        oauth::OAuthProvider::Outlook => {
            oauth::configure_outlook_grants(&mut provider_config, &wanted, previous.as_ref());
        }
    }
    let authorization_context = oauth::OAuthGrantRequest {
        purpose,
        optional,
        scopes: provider_config
            .scopes
            .iter()
            .map(|scope| (*scope).to_owned())
            .collect(),
    };

    let configured_redirect_uri = provider.configured_redirect_uri();

    // Bind before publishing the authorization URL so the browser cannot
    // arrive at an address with no listener behind it.
    let listener = bind_callback_listener(CALLBACK_PLATFORM, configured_redirect_uri.as_deref())
        .await
        .map_err(|error| oauth_runtime_error("could not bind OAuth callback listener", error))?;
    let callback_port = listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()
        .map_err(|error| oauth_runtime_error("could not read OAuth callback port", error))?
        .map_or(0, |address| address.port());

    provider_config.redirect_uri = oauth::redirect_uri_for(
        CALLBACK_PLATFORM,
        configured_redirect_uri.as_deref(),
        callback_port,
    );
    let redirect_uri = provider_config.redirect_uri.clone();

    let oauth_state = oauth::generate_state();
    let code_verifier = oauth::generate_code_verifier();
    let code_challenge = oauth::code_challenge_s256(&code_verifier);
    let authorization_url =
        oauth::build_authorization_url(&provider_config, &oauth_state, &code_challenge).map_err(
            |error| oauth_configuration_error("could not build OAuth authorization URL", error),
        )?;

    let created_at = chrono::Utc::now();
    let expires_at = created_at + chrono::Duration::minutes(15);
    OAuthFlowRepository::new(pool.inner())
        .create(NewOAuthFlowSession {
            state: oauth_state.clone(),
            account_id: input.account_id,
            provider: provider.as_str().to_string(),
            code_verifier,
            created_at,
            expires_at,
            redirect_uri,
            authorization_context: Some(authorization_context),
            created_account: input.created_account.unwrap_or(false),
            permission_step,
        })
        .await
        .map_err(oauth_flow_command_error)?;
    if let Some(listener) = listener {
        let app_state = state.inner().clone();
        let db = pool.inner().clone();
        let listener_state = oauth_state.clone();
        tauri::async_runtime::spawn(async move {
            listen_for_oauth_callback(listener, app_state, db, listener_state).await;
        });
    }

    let browser_result = webbrowser::open(&authorization_url);
    let (browser_opened, browser_error) = match browser_result {
        Ok(_) => (true, None),
        Err(error) => {
            tracing::warn!(%error, "could not open the OAuth authorization URL");
            (
                false,
                Some("backend.errors.oauthBrowserOpenFailed".to_string()),
            )
        }
    };

    Ok(StartOAuthResponse {
        authorization_url,
        state: oauth_state,
        expires_at: expires_at.to_rfc3339(),
        browser_opened,
        browser_error,
    })
}

/// One required purpose, or a set whose members may each be declined.
fn requested_purposes(
    provider: oauth::OAuthProvider,
    purpose: Option<&str>,
    purposes: &[String],
) -> CommandResult<(oauth::OAuthPurpose, Vec<oauth::OAuthPurpose>)> {
    let parse = |value: Option<&str>| {
        let purpose = oauth::OAuthPurpose::parse(value)
            .map_err(|error| oauth_configuration_error("invalid OAuth purpose", error))?;
        if !purpose.needs_consent(provider) {
            return Err(CommandError::new(
                "backend.errors.oauthConfigurationInvalid",
            ));
        }
        Ok(purpose)
    };
    let purpose = parse(purpose)?;
    let mut optional = Vec::new();
    for value in purposes {
        let next = parse(Some(value))?;
        if next != oauth::OAuthPurpose::Mail && !optional.contains(&next) {
            optional.push(next);
        }
    }
    if !optional.is_empty() && purpose != oauth::OAuthPurpose::Mail {
        return Err(CommandError::new(
            "backend.errors.oauthConfigurationInvalid",
        ));
    }
    Ok((purpose, optional))
}

/// Only a set of optional purposes is a step whose decision has to be kept.
fn permission_step(
    provider: oauth::OAuthProvider,
    selected: &[oauth::OAuthPurpose],
    offered: &[String],
    wizard: bool,
) -> CommandResult<Option<PermissionStep>> {
    if selected.is_empty() {
        return Ok(None);
    }
    let (_, mut offered) = requested_purposes(provider, None, offered)?;
    for purpose in selected {
        if !offered.contains(purpose) {
            offered.push(*purpose);
        }
    }
    Ok(Some(PermissionStep {
        offered,
        selected: selected.to_vec(),
        wizard,
    }))
}

#[tauri::command]
pub async fn complete_oauth_flow(
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: CompleteOAuthInput,
) -> CommandResult<OAuthFlowPollResponse> {
    complete_oauth_flow_inner(state.inner(), pool.inner(), input).await
}

/// Poll the durable outcome of this exact state, including across a restart.
#[tauri::command]
pub async fn poll_oauth_flow(
    pool: tauri::State<'_, SqlitePool>,
    input: PollOAuthInput,
) -> CommandResult<OAuthFlowPollResponse> {
    resolve_persisted_oauth_flow(pool.inner(), &input.state, Utc::now()).await
}

/// Flows a freshly started app could still finish, newest first.
#[tauri::command]
pub async fn list_open_oauth_flows(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<OpenOAuthFlow>> {
    let flows = OAuthFlowRepository::new(pool.inner().as_ref())
        .open_flows(chrono::Utc::now())
        .await
        .map_err(oauth_flow_command_error)?;
    Ok(flows.into_iter().map(Into::into).collect())
}

/// End a flow the provider refused or the user cancelled.
///
/// Without this a deep link carrying `error=access_denied` leaves the flow
/// looking pending: the caller would watch a spinner until it times out.
#[tauri::command]
pub async fn abort_oauth_flow(
    pool: tauri::State<'_, SqlitePool>,
    input: AbortOAuthInput,
) -> CommandResult<()> {
    refuse_oauth_authorization(pool.inner(), &input.state, input.error.as_deref()).await;
    Ok(())
}

/// `access_denied` is the user saying no. Any other provider error stays
/// retryable and turns nothing down.
async fn refuse_oauth_authorization(pool: &SqlitePool, state: &str, provider_error: Option<&str>) {
    let denied = provider_error == Some("access_denied");
    let error = CommandError::new(if denied {
        "backend.errors.oauthAuthorizationCancelled"
    } else {
        "backend.errors.oauthProviderRequestFailed"
    });
    record_cancellation(pool, state, &error, denied).await;
}

/// The wizard's optional consent that outlived the process, if any.
#[tauri::command]
pub async fn pending_permission_step(
    pool: tauri::State<'_, SqlitePool>,
) -> CommandResult<Option<PendingPermissionStep>> {
    resolve_pending_permission_step(pool.inner(), Utc::now()).await
}

async fn resolve_pending_permission_step(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> CommandResult<Option<PendingPermissionStep>> {
    let Some(flow) = OAuthFlowRepository::new(pool)
        .pending_permission_step(now)
        .await
        .map_err(oauth_flow_command_error)?
    else {
        return Ok(None);
    };
    let Some(step) = flow.permission_step.as_ref() else {
        return Ok(None);
    };
    let names = |purposes: &[oauth::OAuthPurpose]| {
        purposes
            .iter()
            .map(|purpose| purpose.name().to_string())
            .collect()
    };
    Ok(Some(PendingPermissionStep {
        selected: names(&step.selected),
        offered: names(&step.offered),
        state: flow.state,
        account_id: flow.account_id,
    }))
}

#[tauri::command]
pub async fn finish_permission_step(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    state: String,
) -> CommandResult<()> {
    OAuthFlowRepository::new(pool.inner())
        .finish_permission_step(&account_id, &state)
        .await
        .map_err(oauth_flow_command_error)
}

fn completed_poll_response(connection: OAuthAccountConnection) -> OAuthFlowPollResponse {
    OAuthFlowPollResponse {
        status: "completed".to_string(),
        result: Some(OAuthStatus {
            account_id: connection.account_id,
            provider: connection.provider,
            connected: true,
            has_refresh_token: connection.has_refresh_token,
            expires_at: connection.expires_at,
            granted_scopes: connection.granted_scopes,
        }),
        error: None,
    }
}

fn pending_poll_response() -> OAuthFlowPollResponse {
    OAuthFlowPollResponse {
        status: "pending".to_string(),
        result: None,
        error: None,
    }
}

fn failed_poll_response(error: String) -> OAuthFlowPollResponse {
    OAuthFlowPollResponse {
        status: "failed".to_string(),
        result: None,
        error: Some(error),
    }
}

/// Answer a poll for a flow this process has never seen.
async fn resolve_persisted_oauth_flow(
    pool: &SqlitePool,
    flow_state: &str,
    now: DateTime<Utc>,
) -> CommandResult<OAuthFlowPollResponse> {
    let status = OAuthFlowRepository::new(pool)
        .status(flow_state, now)
        .await
        .map_err(oauth_flow_command_error)?
        .ok_or_else(|| CommandError::new("backend.errors.oauthFlowNotFound"))?;

    Ok(match status.progress {
        OAuthFlowProgress::Authorizing => pending_poll_response(),
        OAuthFlowProgress::Failed(error) => failed_poll_response(error),
        OAuthFlowProgress::Completed(connection) => completed_poll_response(connection),
        OAuthFlowProgress::Exchanging if now <= status.expires_at => pending_poll_response(),
        OAuthFlowProgress::Exchanging => {
            failed_poll_response(CommandError::new("backend.errors.oauthFlowNotFound").encoded())
        }
    })
}

#[tauri::command]
pub async fn oauth_status(
    pool: tauri::State<'_, crate::db::ReadPool>,
    account_id: String,
) -> CommandResult<OAuthStatus> {
    AccountRepository::new(pool.inner().as_ref())
        .oauth_status(&account_id)
        .await
        .map(Into::into)
        .map_err(CommandError::from)
}

async fn complete_oauth_flow_inner(
    state: &AppState,
    pool: &SqlitePool,
    input: CompleteOAuthInput,
) -> CommandResult<OAuthFlowPollResponse> {
    let repository = OAuthFlowRepository::new(pool);
    let session = match repository.consume(&input.state, Utc::now()).await {
        Ok(session) => session,
        Err(OAuthFlowError::NotFoundOrExpired) => {
            return resolve_persisted_oauth_flow(pool, &input.state, Utc::now()).await;
        }
        Err(error) => {
            // Only decryption or decoding errors happen after the verifier is spent.
            let claimed = matches!(
                error,
                OAuthFlowError::CredentialAccess { .. } | OAuthFlowError::InvalidSession { .. }
            );
            let error = oauth_flow_command_error(error);
            if claimed {
                fail_oauth_exchange(&repository, &input.state, &error).await;
            }
            return Err(error);
        }
    };
    match exchange_oauth_code(pool, &input, session).await {
        Ok(connection) => {
            restart_account_poller(state, &connection.account_id);
            crate::commands::server_rules::resume_after_reauth(
                pool,
                &state.queue,
                &connection.account_id,
            )
            .await;
            Ok(completed_poll_response(connection))
        }
        Err(error) => {
            fail_oauth_exchange(&repository, &input.state, &error).await;
            Err(error)
        }
    }
}

async fn exchange_oauth_code(
    pool: &SqlitePool,
    input: &CompleteOAuthInput,
    session: OAuthFlowSession,
) -> CommandResult<OAuthAccountConnection> {
    let provider = oauth::OAuthProvider::parse(&session.provider)
        .map_err(|error| oauth_configuration_error("invalid stored OAuth provider", error))?;
    let mut provider_config = provider
        .load_config()
        .map_err(|error| oauth_configuration_error("could not load OAuth provider", error))?;
    // The exchange must repeat the address the authorization used, character
    // for character, or the provider answers redirect_uri_mismatch. Since that
    // address names a per-flow port, re-deriving it here would be a coin flip.
    if let Some(redirect_uri) = session.redirect_uri.clone() {
        provider_config.redirect_uri = redirect_uri;
    }
    let token =
        oauth::exchange_code_for_token(&provider_config, &input.code, &session.code_verifier)
            .await
            .map_err(|error| oauth_provider_error("OAuth token exchange failed", error))?;
    store_grant(
        pool,
        &input.state,
        &session,
        &provider_config,
        token,
        |access_token| async move { oauth::fetch_identity(provider, &access_token).await },
    )
    .await
}

/// Check the token against what the flow asked for and store it. A refusal
/// here leaves the account's working credentials as they were.
async fn store_grant<F, Fut>(
    pool: &SqlitePool,
    flow_state: &str,
    session: &OAuthFlowSession,
    provider_config: &oauth::OAuthClientConfig,
    mut token: oauth::OAuthTokenPayload,
    identity: F,
) -> CommandResult<OAuthAccountConnection>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<oauth::OAuthIdentity, String>>,
{
    if let Some(request) = session.authorization_context.as_ref() {
        match provider_config.provider {
            oauth::OAuthProvider::Gmail => {
                oauth::validate_google_grant(&mut token, request).map_err(CommandError::new)?;
            }
            oauth::OAuthProvider::Outlook => {
                oauth::validate_outlook_grant(&mut token, request).map_err(CommandError::new)?;
            }
        }
    }
    let identity = identity(token.access_token.clone())
        .await
        .map_err(|error| oauth_provider_error("OAuth identity lookup failed", error))?;
    let adds_access = session
        .authorization_context
        .as_ref()
        .is_some_and(oauth::OAuthGrantRequest::adds_access);
    if adds_access
        && !AccountRepository::new(pool)
            .owns_primary_identity(&session.account_id, &identity.email.trim().to_lowercase())
            .await
            .map_err(CommandError::from)?
    {
        return Err(CommandError::new("backend.errors.oauthAccountMismatch"));
    }
    let now = chrono::Utc::now().to_rfc3339();
    AccountRepository::new(pool)
        .connect_oauth_for_flow(
            &session.account_id,
            provider_config,
            &token,
            &identity,
            &now,
            flow_state,
            adds_access,
        )
        .await
        .map_err(CommandError::from)
}

fn restart_account_poller(state: &AppState, account_id: &str) {
    if let Some(idle) = state.idle_control.get() {
        idle.add_account(account_id);
    }
}

fn oauth_flow_command_error(error: OAuthFlowError) -> CommandError {
    match error {
        OAuthFlowError::NotFoundOrExpired => CommandError::new("backend.errors.oauthFlowNotFound"),
        OAuthFlowError::CredentialAccess { detail } => {
            tracing::error!(%detail, "OAuth verifier could not be protected or unlocked");
            CommandError::new("backend.errors.oauthCredentialAccessFailed")
        }
        OAuthFlowError::InvalidSession { detail } => {
            tracing::error!(%detail, "stored OAuth flow is invalid");
            CommandError::new("backend.errors.oauthFlowInvalid")
        }
        OAuthFlowError::Persistence(error) => {
            tracing::error!(error = ?error, "OAuth flow persistence failed");
            CommandError::new("backend.errors.oauthPersistenceFailed")
        }
    }
}

async fn bind_callback_listener(
    platform: oauth::OAuthPlatform,
    configured_uri: Option<&str>,
) -> std::io::Result<Option<TcpListener>> {
    let pinned = configured_uri.and_then(oauth::pinned_loopback_port);
    if platform == oauth::OAuthPlatform::Mobile && pinned.is_none() {
        return Ok(None);
    }
    let address = configured_uri
        .and_then(|uri| reqwest::Url::parse(uri).ok())
        .filter(|uri| uri.host_str() == Some("[::1]"))
        .map_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), |_| {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        });
    TcpListener::bind((address, pinned.unwrap_or(0)))
        .await
        .map(Some)
}

fn oauth_runtime_error(context: &'static str, error: impl std::fmt::Display) -> CommandError {
    tracing::error!(%error, %context, "OAuth callback listener failed");
    CommandError::new("backend.errors.oauthCallbackUnavailable")
}

fn oauth_configuration_error(context: &'static str, error: String) -> CommandError {
    tracing::error!(%error, %context, "OAuth configuration failed");
    CommandError::new("backend.errors.oauthConfigurationInvalid")
}

fn oauth_provider_error(context: &'static str, error: String) -> CommandError {
    tracing::error!(%error, %context, "OAuth provider request failed");
    CommandError::new("backend.errors.oauthProviderRequestFailed")
}

async fn listen_for_oauth_callback(
    listener: TcpListener,
    state: AppState,
    pool: SqlitePool,
    expected_state: String,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    match wait_for_callback(
        &listener,
        &expected_state,
        deadline,
        std::time::Duration::from_secs(3),
    )
    .await
    {
        Ok((mut stream, query)) => {
            let response = handle_callback_query(&state, &pool, &expected_state, query).await;
            let _ = timeout(std::time::Duration::from_secs(3), async {
                stream.write_all(response.as_bytes()).await?;
                stream.shutdown().await
            })
            .await;
        }
        Err(error) => cancel_oauth_authorization(&pool, &expected_state, &error).await,
    }
}

async fn wait_for_callback(
    listener: &TcpListener,
    expected_state: &str,
    deadline: tokio::time::Instant,
    read_timeout: std::time::Duration,
) -> Result<(tokio::net::TcpStream, OAuthCallbackQuery), CommandError> {
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(CommandError::new("backend.errors.oauthCallbackTimedOut"));
        }

        let (mut stream, _) = tokio::time::timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| CommandError::new("backend.errors.oauthCallbackTimedOut"))?
            .map_err(|_| CommandError::new("backend.errors.oauthCallbackUnavailable"))?;
        let request_deadline = deadline.min(tokio::time::Instant::now() + read_timeout);
        let query =
            tokio::time::timeout_at(request_deadline, read_callback_query(&mut stream)).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(CommandError::new("backend.errors.oauthCallbackTimedOut"));
        }
        if let Ok(Ok(query)) = query {
            if query.state.as_deref() == Some(expected_state) {
                return Ok((stream, query));
            }
        }
        // Stray requests and idle preconnects do not consume the OAuth flow.
        let _ = tokio::time::timeout_at(
            request_deadline,
            stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        )
        .await;
    }
}

async fn handle_callback_query(
    state: &AppState,
    pool: &SqlitePool,
    expected_state: &str,
    query: OAuthCallbackQuery,
) -> String {
    let strings = crate::commands::ui_strings::current();
    if query.state.as_deref() != Some(expected_state) {
        return http_response(
            400,
            "Bad Request",
            &render_oauth_page(
                &strings.oauth_invalid_title,
                &strings.oauth_invalid_state,
                false,
            ),
        );
    }

    if let Some(error) = query.error {
        let detail = query
            .error_description
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| error.clone());
        tracing::info!(%detail, "OAuth authorization was not completed");
        refuse_oauth_authorization(pool, expected_state, Some(&error)).await;
        return http_response(
            400,
            "Bad Request",
            &render_oauth_page(
                &strings.oauth_cancelled_title,
                &strings.oauth_cancelled_message,
                false,
            ),
        );
    }

    let Some(code) = query.code else {
        cancel_oauth_authorization(
            pool,
            expected_state,
            &CommandError::new("backend.errors.oauthCallbackInvalid"),
        )
        .await;
        return http_response(
            400,
            "Bad Request",
            &render_oauth_page(
                &strings.oauth_invalid_title,
                &strings.oauth_missing_code,
                false,
            ),
        );
    };

    match complete_oauth_flow_inner(
        state,
        pool,
        CompleteOAuthInput {
            state: expected_state.to_string(),
            code,
        },
    )
    .await
    {
        Ok(response) if response.status == "pending" => http_response(202, "Accepted", ""),
        Ok(OAuthFlowPollResponse {
            result: Some(status),
            ..
        }) => http_response(
            200,
            "OK",
            &render_oauth_page(
                &strings.oauth_connected_title,
                &strings.oauth_connected_message.replace(
                    "{provider}",
                    provider_label(&status.provider, &strings.oauth_provider_fallback),
                ),
                true,
            ),
        ),
        _ => http_response(
            500,
            "Internal Server Error",
            &render_oauth_page(
                &strings.oauth_failed_title,
                &strings.oauth_failed_message,
                false,
            ),
        ),
    }
}

async fn read_callback_query(
    stream: &mut tokio::net::TcpStream,
) -> Result<OAuthCallbackQuery, String> {
    let request = read_http_request(stream).await?;
    let request_line = request
        .lines()
        .next()
        .ok_or_else(|| "empty oauth callback request".to_string())?;

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    if method != "GET" {
        return Err(format!("unexpected oauth callback method: {method}"));
    }

    let path = parts
        .next()
        .ok_or_else(|| "missing oauth callback path".to_string())?;
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{path}"))
        .map_err(|err| format!("invalid oauth callback url: {err}"))?;

    if url.path() != "/oauth/callback" {
        return Err(format!("unexpected oauth callback path: {}", url.path()));
    }

    let mut query = OAuthCallbackQuery::default();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" => query.state = Some(value.into_owned()),
            "code" => query.code = Some(value.into_owned()),
            "error" => query.error = Some(value.into_owned()),
            "error_description" => query.error_description = Some(value.into_owned()),
            _ => {}
        }
    }

    Ok(query)
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Result<String, String> {
    let mut buffer = [0_u8; 2048];
    let mut request = Vec::with_capacity(4096);

    loop {
        let read = timeout(std::time::Duration::from_secs(3), stream.read(&mut buffer))
            .await
            .map_err(|_| "oauth callback read timed out".to_string())?
            .map_err(|err| format!("failed to read oauth callback: {err}"))?;
        if read == 0 {
            break;
        }

        request.extend_from_slice(&buffer[..read]);
        if request.len() > 16384 {
            return Err("oauth callback headers too large".to_string());
        }
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }

    String::from_utf8(request).map_err(|_| "oauth callback was not valid utf-8".to_string())
}

fn http_response(status: u16, reason: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

fn render_oauth_page(title: &str, message: &str, success: bool) -> String {
    render_oauth_page_with(
        &crate::commands::ui_strings::current(),
        title,
        message,
        success,
    )
}

fn render_oauth_page_with(
    strings: &crate::commands::ui_strings::UiStrings,
    title: &str,
    message: &str,
    success: bool,
) -> String {
    let (tone, icon) = if success {
        (
            "success",
            "<svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"m5 12.5 4.25 4.25L19 7\"/></svg>",
        )
    } else {
        (
            "error",
            "<svg viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"M12 7.5v5\"/><path d=\"M12 16.5h.01\"/><circle cx=\"12\" cy=\"12\" r=\"9\"/></svg>",
        )
    };
    format!(
        "<!doctype html><html lang=\"{}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>:root{{color-scheme:dark;--bg:#1d1f23;--text:#e9eaec;--secondary:#a3a7ae;--tertiary:#6d7178;--success:#3fb950;--error:#f85149}}*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;padding:32px;display:grid;place-items:center;background:var(--bg);color:var(--text);font-family:Inter,system-ui,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;-webkit-font-smoothing:antialiased}}main{{width:min(420px,100%);text-align:center}}.outcome{{width:40px;height:40px;margin:0 auto 20px}}.outcome svg{{display:block;width:100%;height:100%;fill:none;stroke:currentColor;stroke-width:1.75;stroke-linecap:round;stroke-linejoin:round}}.outcome.success{{color:var(--success)}}.outcome.error{{color:var(--error)}}h1{{margin:0;font-size:22px;line-height:1.25;font-weight:700;letter-spacing:-.02em}}p{{margin:0}}.message{{margin-top:10px;color:var(--secondary);font-size:14px;line-height:1.6}}.hint{{margin-top:24px;color:var(--tertiary);font-size:13px;line-height:1.5}}@media (prefers-color-scheme:light){{:root{{color-scheme:light;--bg:#f2f2f4;--text:#1c1e22;--secondary:#5b6069;--tertiary:#8f939b}}}}@media (max-width:480px){{body{{padding:24px}}}}</style></head><body><main><div class=\"outcome {tone}\">{icon}</div><h1>{}</h1><p class=\"message\">{}</p><p class=\"hint\">{}</p></main></body></html>",
        escape_html(&strings.lang),
        escape_html(title),
        escape_html(title),
        escape_html(message),
        escape_html(&strings.oauth_close_hint),
    )
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn provider_label<'a>(provider: &'a str, fallback: &'a str) -> &'a str {
    match provider {
        "gmail" => "Gmail",
        "outlook" => "Outlook",
        _ => fallback,
    }
}

async fn cancel_oauth_authorization(pool: &SqlitePool, state: &str, error: &CommandError) {
    record_cancellation(pool, state, error, false).await;
}

async fn record_cancellation(pool: &SqlitePool, state: &str, error: &CommandError, refused: bool) {
    if let Err(persistence) = OAuthFlowRepository::new(pool)
        .cancel_authorization(state, &error.encoded(), refused, Utc::now())
        .await
    {
        tracing::error!(error = ?persistence, "cancelled OAuth authorization could not be recorded");
    }
}

async fn fail_oauth_exchange(
    repository: &OAuthFlowRepository<'_>,
    state: &str,
    error: &CommandError,
) {
    if let Err(persistence) = repository.fail_exchange(state, &error.encoded()).await {
        tracing::error!(error = ?persistence, "failed OAuth exchange could not be recorded");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn connected_oauth_account_restarts_its_poller() {
        let state = crate::AppState::default();
        let (idle, mut commands) = crate::sync::idle::IdleControl::test_channel();
        assert!(state.idle_control.set(idle).is_ok());
        super::restart_account_poller(&state, "new-oauth-account");
        assert!(matches!(commands.try_recv().unwrap(),
            crate::sync::idle::IdleCommand::AddAccount(id) if id == "new-oauth-account"));
    }

    #[tokio::test]
    async fn idle_and_wrong_state_connections_do_not_consume_the_callback() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            super::wait_for_callback(
                &listener,
                "expected",
                tokio::time::Instant::now() + std::time::Duration::from_secs(2),
                std::time::Duration::from_millis(50),
            )
            .await
        });
        let _idle = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut wrong = tokio::net::TcpStream::connect(address).await.unwrap();
        wrong
            .write_all(b"GET /oauth/callback?state=wrong&code=evil HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut valid = tokio::net::TcpStream::connect(address).await.unwrap();
        valid
            .write_all(b"GET /oauth/callback?state=expected&code=good HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let (_, query) = task.await.unwrap().unwrap();
        assert_eq!(query.code.as_deref(), Some("good"));
    }

    #[tokio::test]
    async fn a_ready_connection_cannot_extend_an_expired_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _queued = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let result = super::wait_for_callback(
            &listener,
            "expected",
            tokio::time::Instant::now(),
            std::time::Duration::from_secs(3),
        )
        .await;
        assert_eq!(
            result.err().unwrap().key,
            "backend.errors.oauthCallbackTimedOut"
        );
    }

    #[tokio::test]
    async fn callback_deadline_bounds_an_idle_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _idle = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let result = super::wait_for_callback(
            &listener,
            "expected",
            tokio::time::Instant::now() + std::time::Duration::from_millis(50),
            std::time::Duration::from_secs(3),
        )
        .await;
        assert_eq!(
            result.err().unwrap().key,
            "backend.errors.oauthCallbackTimedOut"
        );
    }

    #[cfg(desktop)]
    use super::render_oauth_page;
    use super::{oauth_flow_command_error, resolve_persisted_oauth_flow, CommandError};
    use chrono::{DateTime, Duration, Utc};
    use satchel_core::db::oauth::OAuthFlowError;
    use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};

    #[test]
    fn a_purpose_set_is_deduplicated_and_cannot_mix_with_a_required_purpose() {
        use super::{oauth::OAuthProvider, oauth::OAuthPurpose, requested_purposes};
        let set = |provider, purpose, values: &[&str]| {
            let values: Vec<String> = values.iter().map(|value| value.to_string()).collect();
            requested_purposes(provider, purpose, &values)
        };
        assert_eq!(
            set(
                OAuthProvider::Gmail,
                None,
                &["calendar", "rules", "calendar"]
            )
            .unwrap(),
            (
                OAuthPurpose::Mail,
                vec![OAuthPurpose::Calendar, OAuthPurpose::Rules]
            )
        );
        assert_eq!(
            set(OAuthProvider::Gmail, Some("rules"), &[]).unwrap(),
            (OAuthPurpose::Rules, Vec::new())
        );
        assert!(set(OAuthProvider::Gmail, Some("rules"), &["calendar"]).is_err());
        assert!(set(OAuthProvider::Gmail, None, &["drive"]).is_err());
        assert!(set(OAuthProvider::Outlook, None, &["contacts"]).is_err());
        assert!(set(OAuthProvider::Outlook, Some("contacts"), &[]).is_err());
    }

    #[tokio::test]
    async fn mobile_configured_loopback_callback_accepts_the_browser_request() {
        use super::{bind_callback_listener, oauth, read_callback_query};
        use tokio::io::AsyncWriteExt;

        let reserved = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reserved.local_addr().unwrap().port();
        drop(reserved);
        let uri = format!("http://127.0.0.1:{port}/oauth/callback");
        let listener = bind_callback_listener(oauth::OAuthPlatform::Mobile, Some(&uri))
            .await
            .unwrap()
            .expect("the configured mobile callback must have a listener");
        let request = tokio::spawn(async move {
            let mut browser = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                .await
                .expect("the browser callback must not be refused");
            browser.write_all(b"GET /oauth/callback?state=flow&code=fixture-code HTTP/1.1\r\nHost: localhost\r\n\r\n").await.unwrap();
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        let query = read_callback_query(&mut stream).await.unwrap();
        assert_eq!(query.state.as_deref(), Some("flow"));
        assert_eq!(query.code.as_deref(), Some("fixture-code"));
        request.await.unwrap();
    }

    #[tokio::test]
    async fn mobile_deep_link_callback_does_not_bind_a_socket() {
        use super::{bind_callback_listener, oauth};

        for uri in [
            None,
            Some(oauth::MOBILE_REDIRECT_URI),
            Some("https://satchel.test/cb"),
        ] {
            assert!(bind_callback_listener(oauth::OAuthPlatform::Mobile, uri)
                .await
                .unwrap()
                .is_none());
        }
        let listener = bind_callback_listener(oauth::OAuthPlatform::Desktop, None)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(listener.local_addr().unwrap().port(), 0);
    }

    /// A database with the flow tables and one account, and no keychain in
    /// sight: `status` never decrypts, and account configs pass plaintext
    /// through, so these tests read exactly what a restarted app would.
    async fn pool_with_account() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, sync_state, color,
              is_active, created_at, updated_at)
             VALUES ('account', 'Account', 'user@example.com', 'gmail', '{}', '', '{}',
                     '#000000', 1, ?, ?)",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("account");
        pool
    }

    const GOOGLE: &str = satchel_core::utils::oauth::GOOGLE_MAIL_SCOPE;

    /// A connected account of each provider, signed in with `client`.
    async fn connected_account(pool: &SqlitePool, provider: &str, client: &str) -> String {
        satchel_core::utils::crypto::seed_master_key_for_tests();
        let config = serde_json::json!({"oauth": {
            "provider": provider, "client_id": client, "access_token": "old-access",
            "refresh_token": "old-refresh", "scope": "previous-scope",
        }})
        .to_string();
        let config = crate::commands::accounts::encrypt_account_config("account", &config).unwrap();
        sqlx::query("UPDATE accounts SET provider = ?, config = ? WHERE id = 'account'")
            .bind(provider)
            .bind(&config)
            .execute(pool)
            .await
            .expect("connect");
        config
    }

    async fn stored_config(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'account'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn stored_oauth(pool: &SqlitePool) -> satchel_core::utils::oauth::StoredOAuthConfig {
        let config = crate::commands::accounts::decrypt_account_config(
            "account",
            &stored_config(pool).await,
        )
        .unwrap();
        satchel_core::utils::oauth::load_stored_oauth(&config).unwrap()
    }

    async fn dismissed(pool: &SqlitePool) -> Vec<String> {
        let stored: String = sqlx::query_scalar(
            "SELECT permission_hint_dismissed FROM accounts WHERE id = 'account'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let mut values: Vec<String> = stored.split_whitespace().map(str::to_owned).collect();
        values.sort();
        values
    }

    /// The wizard offered calendar and rules; calendar was ticked.
    async fn start_wizard_step(pool: &SqlitePool, provider: &str) {
        let extra = if provider == "gmail" {
            satchel_core::utils::oauth::GOOGLE_CALENDAR_SCOPE
        } else {
            "Calendars.ReadWrite"
        };
        start_step(
            pool,
            provider,
            "flow",
            Calendar,
            extra,
            &["calendar", "rules"],
        )
        .await;
    }

    use satchel_core::utils::oauth::OAuthPurpose::{Calendar, Contacts};

    /// A flow for `state` that asks for `optional` on top of mail.
    async fn start_step(
        pool: &SqlitePool,
        provider: &str,
        state: &str,
        optional: satchel_core::utils::oauth::OAuthPurpose,
        extra_scope: &str,
        offered: &[&str],
    ) {
        use satchel_core::db::oauth::{NewOAuthFlowSession, OAuthFlowRepository};
        use satchel_core::utils::oauth::{OAuthGrantRequest, OAuthProvider, OAuthPurpose};
        satchel_core::utils::crypto::seed_master_key_for_tests();
        let provider_kind = OAuthProvider::parse(provider).unwrap();
        let mut scopes: Vec<String> = match provider_kind {
            OAuthProvider::Gmail => vec![GOOGLE.to_string()],
            OAuthProvider::Outlook => vec!["Mail.ReadWrite".into(), "Mail.Send".into()],
        };
        scopes.push(extra_scope.to_string());
        let now = Utc::now();
        OAuthFlowRepository::new(pool)
            .create(NewOAuthFlowSession {
                state: state.into(),
                account_id: "account".into(),
                provider: provider.into(),
                code_verifier: "verifier".into(),
                created_at: now,
                expires_at: now + Duration::minutes(15),
                redirect_uri: "http://127.0.0.1:1/x".into(),
                created_account: false,
                authorization_context: Some(OAuthGrantRequest {
                    purpose: OAuthPurpose::Mail,
                    optional: vec![optional],
                    scopes,
                }),
                permission_step: super::permission_step(
                    provider_kind,
                    &[optional],
                    &offered
                        .iter()
                        .map(|name| name.to_string())
                        .collect::<Vec<_>>(),
                    true,
                )
                .unwrap(),
            })
            .await
            .unwrap();
    }

    async fn answer(
        pool: &SqlitePool,
        provider: &str,
        client: &str,
        refresh_token: Option<&str>,
        scope: Option<&str>,
    ) -> super::CommandResult<satchel_core::db::accounts::OAuthAccountConnection> {
        answer_flow(pool, "flow", provider, client, refresh_token, scope).await
    }

    async fn answer_flow(
        pool: &SqlitePool,
        state: &str,
        provider: &str,
        client: &str,
        refresh_token: Option<&str>,
        scope: Option<&str>,
    ) -> super::CommandResult<satchel_core::db::accounts::OAuthAccountConnection> {
        let session = consume_flow(pool, state).await;
        store_flow(
            pool,
            state,
            &session,
            provider,
            client,
            refresh_token,
            scope,
        )
        .await
    }

    async fn consume_flow(
        pool: &SqlitePool,
        state: &str,
    ) -> satchel_core::db::oauth::OAuthFlowSession {
        super::OAuthFlowRepository::new(pool)
            .consume(state, Utc::now())
            .await
            .unwrap()
    }

    async fn store_flow(
        pool: &SqlitePool,
        state: &str,
        session: &satchel_core::db::oauth::OAuthFlowSession,
        provider: &str,
        client: &str,
        refresh_token: Option<&str>,
        scope: Option<&str>,
    ) -> super::CommandResult<satchel_core::db::accounts::OAuthAccountConnection> {
        use satchel_core::utils::oauth::{OAuthIdentity, OAuthProvider, OAuthTokenPayload};
        let config = satchel_core::utils::oauth::OAuthClientConfig {
            provider: OAuthProvider::parse(provider).unwrap(),
            client_id: client.into(),
            client_secret: None,
            redirect_uri: "http://127.0.0.1:1/x".into(),
            auth_url: String::new(),
            token_url: String::new(),
            scopes: Vec::new(),
        };
        let token = OAuthTokenPayload {
            access_token: "new-access".into(),
            refresh_token: refresh_token.map(str::to_owned),
            token_type: Some("Bearer".into()),
            scope: scope.map(str::to_owned),
            expires_at: None,
        };
        super::store_grant(pool, state, session, &config, token, |_| async {
            Ok(OAuthIdentity {
                email: "user@example.com".into(),
                display_name: None,
            })
        })
        .await
    }

    #[tokio::test]
    async fn a_combined_consent_without_the_mail_permission_changes_nothing() {
        for (provider, scope) in [
            ("gmail", satchel_core::utils::oauth::GOOGLE_CALENDAR_SCOPE),
            ("outlook", "Mail.ReadWrite Calendars.ReadWrite"),
        ] {
            let pool = pool_with_account().await;
            let before = connected_account(&pool, provider, "client").await;
            start_wizard_step(&pool, provider).await;
            let error = answer(&pool, provider, "client", Some("new"), Some(scope))
                .await
                .expect_err("mail is required");
            assert_eq!(error.key, "backend.errors.oauthMailPermissionRequired");
            assert_eq!(stored_config(&pool).await, before);
            assert!(dismissed(&pool).await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_partly_granted_consent_is_stored_and_the_rest_dismissed() {
        for (provider, scope) in [("gmail", GOOGLE), ("outlook", "Mail.ReadWrite Mail.Send")] {
            let pool = pool_with_account().await;
            connected_account(&pool, provider, "client").await;
            start_wizard_step(&pool, provider).await;
            answer(&pool, provider, "client", Some("new"), Some(scope))
                .await
                .expect("stored");
            assert_eq!(stored_oauth(&pool).await.scope.as_deref(), Some(scope));
            assert_eq!(dismissed(&pool).await, ["calendar", "rules"]);
        }
    }

    #[tokio::test]
    async fn a_consent_that_would_lose_the_refresh_token_is_refused() {
        for (provider, scope) in [("gmail", GOOGLE), ("outlook", "Mail.ReadWrite Mail.Send")] {
            for token in [None, Some("  ")] {
                let pool = pool_with_account().await;
                let before = connected_account(&pool, provider, "older-client").await;
                start_wizard_step(&pool, provider).await;
                let error = answer(&pool, provider, "client", token, Some(scope))
                    .await
                    .expect_err("nothing to refresh with");
                assert_eq!(error.key, "backend.errors.oauthRefreshTokenMissing");
                assert_eq!(stored_config(&pool).await, before);
                assert!(dismissed(&pool).await.is_empty());

                // The same client keeps the token it already holds.
                let pool = pool_with_account().await;
                connected_account(&pool, provider, "client").await;
                start_wizard_step(&pool, provider).await;
                answer(&pool, provider, "client", token, Some(scope))
                    .await
                    .expect("stored");
                assert_eq!(
                    stored_oauth(&pool).await.refresh_token.as_deref(),
                    Some("old-refresh")
                );
            }
        }
    }

    /// A database on disk, so the second pool stands for the next process.
    async fn file_pool(directory: &tempfile::TempDir) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&format!(
                "sqlite://{}?mode=rwc",
                directory.path().join("satchel.db").display()
            ))
            .await
            .expect("database");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT OR IGNORE INTO accounts
             (id, display_name, email, provider, config, credentials_ref, sync_state, color,
              is_active, created_at, updated_at)
             VALUES ('account', 'Account', 'user@example.com', 'gmail', '{}', '', '{}',
                     '#000000', 1, ?, ?)",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .expect("account");
        pool
    }

    async fn recovered(pool: &SqlitePool) -> Option<super::PendingPermissionStep> {
        super::resolve_pending_permission_step(pool, Utc::now())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_wizard_recovers_a_consent_answered_before_or_after_a_restart() {
        let granted = format!(
            "{GOOGLE} {}",
            satchel_core::utils::oauth::GOOGLE_CALENDAR_SCOPE
        );
        for answered_first in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let pool = file_pool(&directory).await;
            connected_account(&pool, "gmail", "client").await;
            start_wizard_step(&pool, "gmail").await;
            if answered_first {
                answer(&pool, "gmail", "client", Some("new"), Some(&granted))
                    .await
                    .unwrap();
            }
            pool.close().await;

            let pool = file_pool(&directory).await;
            let step = recovered(&pool).await.expect("pending step");
            let poll = || resolve_persisted_oauth_flow(&pool, "flow", Utc::now());
            assert_eq!(step.selected, ["calendar"]);
            assert_eq!(step.offered, ["calendar", "rules"]);
            if !answered_first {
                assert_eq!(poll().await.unwrap().status, "pending");
                answer(&pool, "gmail", "client", Some("new"), Some(&granted))
                    .await
                    .unwrap();
            }
            let step = recovered(&pool).await.expect("outcome");
            assert_eq!(poll().await.unwrap().status, "completed");
            assert_eq!(dismissed(&pool).await, ["rules"]);

            super::OAuthFlowRepository::new(&pool)
                .finish_permission_step(&step.account_id, "flow")
                .await
                .unwrap();
            assert!(recovered(&pool).await.is_none());
        }
    }

    const CONTACTS: &str = satchel_core::utils::oauth::GOOGLE_CONTACTS_SCOPE;
    const ALL: &[&str] = &["calendar", "contacts", "rules"];
    const CALENDAR: &str = satchel_core::utils::oauth::GOOGLE_CALENDAR_SCOPE;

    #[tokio::test]
    async fn a_retry_replaces_the_attempt_that_timed_out() {
        // Calendar times out on the client, Contacts is retried and lands, then the
        // browser finally answers the Calendar consent.
        let pool = pool_with_account().await;
        connected_account(&pool, "gmail", "client").await;
        start_step(&pool, "gmail", "calendar-attempt", Calendar, CALENDAR, ALL).await;
        start_step(&pool, "gmail", "contacts-attempt", Contacts, CONTACTS, ALL).await;
        answer_flow(
            &pool,
            "contacts-attempt",
            "gmail",
            "client",
            Some("new"),
            Some(&format!("{GOOGLE} {CONTACTS}")),
        )
        .await
        .expect("the retry lands");

        let repository = super::OAuthFlowRepository::new(&pool);
        assert!(matches!(
            repository.consume("calendar-attempt", Utc::now()).await,
            Err(satchel_core::db::oauth::OAuthFlowError::NotFoundOrExpired)
        ));
        let poll = resolve_persisted_oauth_flow(&pool, "calendar-attempt", Utc::now())
            .await
            .unwrap();
        assert_eq!(
            (poll.status.as_str(), poll.error.as_deref()),
            ("failed", Some("backend.errors.oauthFlowSuperseded"))
        );
        let scope = stored_oauth(&pool).await.scope.unwrap();
        assert!(
            scope.contains(CONTACTS) && !scope.contains(CALENDAR),
            "{scope}"
        );
        // Only the attempt that is still current is the wizard's step.
        let step = recovered(&pool).await.expect("current step");
        assert_eq!(step.state, "contacts-attempt");
    }

    #[tokio::test]
    async fn an_exchange_in_flight_cannot_overwrite_the_retry() {
        let pool = pool_with_account().await;
        connected_account(&pool, "gmail", "client").await;
        start_step(&pool, "gmail", "calendar-attempt", Calendar, CALENDAR, ALL).await;
        // The callback came in: the verifier is spent, the token request is out.
        let spent = consume_flow(&pool, "calendar-attempt").await;
        start_step(&pool, "gmail", "contacts-attempt", Contacts, CONTACTS, ALL).await;
        answer_flow(
            &pool,
            "contacts-attempt",
            "gmail",
            "client",
            Some("new"),
            Some(&format!("{GOOGLE} {CONTACTS}")),
        )
        .await
        .expect("the retry lands");
        let landed = stored_config(&pool).await;

        let late = store_flow(
            &pool,
            "calendar-attempt",
            &spent,
            "gmail",
            "client",
            Some("late"),
            Some(&format!("{GOOGLE} {CALENDAR}")),
        )
        .await
        .expect_err("superseded");
        assert_eq!(late.key, "backend.errors.oauthFlowSuperseded");
        assert_eq!(stored_config(&pool).await, landed);
        assert_eq!(dismissed(&pool).await, ["calendar", "rules"]);
    }

    #[tokio::test]
    async fn an_expired_wizard_step_comes_back_as_a_retryable_timeout() {
        let pool = pool_with_account().await;
        connected_account(&pool, "gmail", "client").await;
        start_wizard_step(&pool, "gmail").await;
        // Long past the verifier's expiry, and past the outcome retention.
        let later = Utc::now() + Duration::days(3);
        let step = super::resolve_pending_permission_step(&pool, later)
            .await
            .unwrap()
            .expect("kept until finished");
        assert_eq!(step.selected, ["calendar"]);
        let poll = resolve_persisted_oauth_flow(&pool, "flow", later)
            .await
            .unwrap();
        assert_eq!(
            poll.error.as_deref(),
            Some("backend.errors.oauthCallbackTimedOut")
        );
        assert!(dismissed(&pool).await.is_empty());
        // Another flow's start must not sweep it away either.
        start_step(&pool, "gmail", "other", Contacts, CONTACTS, ALL).await;
    }

    #[tokio::test]
    async fn only_a_denial_turns_the_offered_permissions_down() {
        for (provider_error, key, turned_down) in [
            (
                Some("access_denied"),
                "backend.errors.oauthAuthorizationCancelled",
                vec!["calendar", "rules"],
            ),
            (
                Some("server_error"),
                "backend.errors.oauthProviderRequestFailed",
                vec![],
            ),
            (None, "backend.errors.oauthProviderRequestFailed", vec![]),
        ] {
            let pool = pool_with_account().await;
            start_wizard_step(&pool, "gmail").await;
            super::refuse_oauth_authorization(&pool, "flow", provider_error).await;
            assert!(recovered(&pool).await.is_some());
            let outcome = resolve_persisted_oauth_flow(&pool, "flow", Utc::now())
                .await
                .unwrap();
            assert_eq!(outcome.status, "failed");
            assert_eq!(
                outcome.error.as_deref(),
                Some(CommandError::new(key).encoded().as_str())
            );
            assert_eq!(dismissed(&pool).await, turned_down);
        }
        let pool = pool_with_account().await;
        start_wizard_step(&pool, "gmail").await;
        super::cancel_oauth_authorization(
            &pool,
            "flow",
            &CommandError::new("backend.errors.oauthCallbackTimedOut"),
        )
        .await;
        assert!(dismissed(&pool).await.is_empty());
    }

    async fn insert_session(
        pool: &SqlitePool,
        created_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) {
        sqlx::query(
            "INSERT INTO oauth_flow_sessions
             (state, account_id, provider, encrypted_code_verifier, created_at, expires_at,
              redirect_uri)
             VALUES ('flow', 'account', 'gmail', 'enc:v1:x', ?, ?, 'http://127.0.0.1:1/x')",
        )
        .bind(created_at.to_rfc3339())
        .bind(expires_at.to_rfc3339())
        .execute(pool)
        .await
        .expect("session");
    }

    async fn insert_outcome(
        pool: &SqlitePool,
        created_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        error_key: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO oauth_flow_outcomes
             (state, account_id, provider, created_at, expires_at, error_key)
             VALUES ('flow', 'account', 'gmail', ?, ?, ?)",
        )
        .bind(created_at.to_rfc3339())
        .bind(expires_at.to_rfc3339())
        .bind(error_key)
        .execute(pool)
        .await
        .expect("outcome");
    }

    async fn connect_account(pool: &SqlitePool, connected_at: DateTime<Utc>) {
        let config = serde_json::json!({
            "oauth": {
                "provider": "gmail",
                "refresh_token": "refresh",
                "expires_at": (connected_at + Duration::hours(1)).to_rfc3339(),
                "connected_at": connected_at.to_rfc3339(),
            }
        })
        .to_string();
        satchel_core::utils::crypto::seed_master_key_for_tests();
        let config = crate::commands::accounts::encrypt_account_config("account", &config).unwrap();
        sqlx::query("UPDATE accounts SET config = ? WHERE id = 'account'")
            .bind(config)
            .execute(pool)
            .await
            .expect("connect");
    }

    #[tokio::test]
    async fn a_flow_this_process_never_saw_is_still_pending_until_it_expires() {
        let pool = pool_with_account().await;
        let now = Utc::now();
        insert_session(&pool, now, now + Duration::minutes(15)).await;

        let response = resolve_persisted_oauth_flow(&pool, "flow", now)
            .await
            .expect("poll");
        assert_eq!(response.status, "pending");
    }

    #[tokio::test]
    async fn an_expired_or_unknown_flow_stays_a_not_found_error() {
        let pool = pool_with_account().await;
        let now = Utc::now();
        insert_session(
            &pool,
            now - Duration::minutes(30),
            now - Duration::minutes(15),
        )
        .await;

        let expired = resolve_persisted_oauth_flow(&pool, "flow", now)
            .await
            .expect_err("expired");
        assert_eq!(expired.key, "backend.errors.oauthFlowNotFound");
        let unknown = resolve_persisted_oauth_flow(&pool, "never-existed", now)
            .await
            .expect_err("unknown");
        assert_eq!(unknown.key, "backend.errors.oauthFlowNotFound");
    }

    #[tokio::test]
    async fn a_recorded_failure_reaches_a_poll_from_a_later_process() {
        let pool = pool_with_account().await;
        let now = Utc::now();
        let cancelled = CommandError::new("backend.errors.oauthAuthorizationCancelled");
        insert_outcome(
            &pool,
            now,
            now + Duration::minutes(15),
            Some(&cancelled.encoded()),
        )
        .await;

        let response = resolve_persisted_oauth_flow(&pool, "flow", now)
            .await
            .expect("poll");
        assert_eq!(response.status, "failed");
        assert_eq!(
            response.error.as_deref(),
            Some(cancelled.encoded().as_str())
        );
    }

    #[tokio::test]
    async fn a_spent_verifier_reports_completion_from_the_account_it_connected() {
        let pool = pool_with_account().await;
        let now = Utc::now();
        insert_outcome(&pool, now, now + Duration::minutes(15), None).await;

        // The duplicate callback sees the in-flight exchange and cannot fail it.
        let app = crate::AppState::default();
        let input = super::CompleteOAuthInput {
            state: "flow".into(),
            code: "duplicate".into(),
        };
        let duplicate = super::complete_oauth_flow_inner(&app, &pool, input.clone())
            .await
            .expect("duplicate callback");
        assert_eq!(duplicate.status, "pending");
        super::cancel_oauth_authorization(
            &pool,
            "flow",
            &CommandError::new("backend.errors.oauthAuthorizationCancelled"),
        )
        .await;
        assert_eq!(
            resolve_persisted_oauth_flow(&pool, "flow", now)
                .await
                .unwrap()
                .status,
            "pending"
        );

        satchel_core::utils::crypto::seed_master_key_for_tests();
        let empty_config =
            crate::commands::accounts::encrypt_account_config("account", "{}").unwrap();
        sqlx::query("UPDATE accounts SET config = ? WHERE id = 'account'")
            .bind(empty_config)
            .execute(&pool)
            .await
            .unwrap();
        let connection = satchel_core::db::accounts::AccountRepository::new(&pool)
            .connect_oauth_for_flow(
                "account",
                &super::oauth::OAuthClientConfig {
                    provider: super::oauth::OAuthProvider::Gmail,
                    client_id: "fixture".into(),
                    client_secret: None,
                    redirect_uri: "http://127.0.0.1:1/x".into(),
                    auth_url: String::new(),
                    token_url: String::new(),
                    scopes: vec![],
                },
                &super::oauth::OAuthTokenPayload {
                    access_token: "fixture-access".into(),
                    refresh_token: Some("fixture-refresh".into()),
                    token_type: Some("Bearer".into()),
                    scope: Some("mail".into()),
                    expires_at: None,
                },
                &super::oauth::OAuthIdentity {
                    email: "user@example.com".into(),
                    display_name: None,
                },
                &now.to_rfc3339(),
                "flow",
                false,
            )
            .await
            .expect("store grant and flow outcome atomically");
        assert_eq!(connection.account_id, "account");
        let duplicate = super::complete_oauth_flow_inner(&app, &pool, input)
            .await
            .expect("completed duplicate");
        assert_eq!(duplicate.status, "completed");
        let completed = resolve_persisted_oauth_flow(&pool, "flow", now)
            .await
            .expect("poll");
        assert_eq!(completed.status, "completed");
        assert_eq!(
            completed.result.map(|status| status.account_id),
            Some("account".to_string())
        );
    }

    #[tokio::test]
    async fn a_token_refresh_does_not_complete_an_unfinished_authorization() {
        let pool = pool_with_account().await;
        let now = Utc::now();
        // Refresh rewrites connected_at while the reconnect is in progress.
        insert_outcome(&pool, now, now + Duration::minutes(15), None).await;
        connect_account(&pool, now + Duration::seconds(2)).await;

        let pending = resolve_persisted_oauth_flow(&pool, "flow", now)
            .await
            .expect("poll");
        assert_eq!(pending.status, "pending");

        // Only this state’s own completion can keep it from expiring.
        let over = resolve_persisted_oauth_flow(&pool, "flow", now + Duration::minutes(16))
            .await
            .expect("poll");
        assert_eq!(over.status, "failed");
    }

    /// The redirect URI the flow announces, decided before anything is bound.
    ///
    /// Only the desktop arm can be observed here — `cargo test` never runs on
    /// an Android or iOS target — so this pins the constant this build picked;
    /// the mobile arm is covered in `satchel_core::utils::oauth`.
    #[cfg(desktop)]
    #[test]
    fn a_desktop_build_redirects_to_its_own_loopback_port_unless_one_is_configured() {
        use satchel_core::utils::oauth::{redirect_uri_for, OAuthPlatform};

        assert_eq!(super::CALLBACK_PLATFORM, OAuthPlatform::Desktop);
        assert_eq!(
            redirect_uri_for(super::CALLBACK_PLATFORM, None, 49152),
            "http://127.0.0.1:49152/oauth/callback"
        );
        assert_eq!(
            redirect_uri_for(
                super::CALLBACK_PLATFORM,
                Some("http://127.0.0.1:8765/oauth/callback"),
                49152
            ),
            "http://127.0.0.1:8765/oauth/callback"
        );
    }

    #[test]
    fn oauth_repository_errors_use_redacted_stable_keys() {
        assert_eq!(
            oauth_flow_command_error(OAuthFlowError::NotFoundOrExpired).key,
            "backend.errors.oauthFlowNotFound"
        );
        let secret = "secret verifier detail";
        let error = oauth_flow_command_error(OAuthFlowError::CredentialAccess {
            detail: secret.into(),
        });
        let serialized = serde_json::to_string(&error).unwrap();
        assert_eq!(error.key, "backend.errors.oauthCredentialAccessFailed");
        assert!(!serialized.contains(secret));
    }

    #[cfg(desktop)]
    #[test]
    fn oauth_page_uses_the_app_palette_without_legacy_card_chrome() {
        let strings = crate::commands::ui_strings::current();
        let html = render_oauth_page(
            "Satchel connected",
            "Gmail is now connected to Satchel.",
            true,
        );

        assert!(html.contains("--bg:#1d1f23"));
        assert!(html.contains("class=\"outcome success\""));
        assert!(html.contains(&format!("<html lang=\"{}\">", strings.lang)));
        assert!(html.contains(&strings.oauth_close_hint));
        assert!(!html.contains("zur App zurückkehren"));
        assert!(!html.contains("class=\"badge\""));
        assert!(!html.contains("box-shadow"));
        assert!(!html.contains("<main><div class=\"badge\""));
    }

    #[test]
    fn oauth_page_escapes_the_language_tag() {
        let strings = crate::commands::ui_strings::UiStrings {
            lang: "en\"><script>alert(1)</script>".into(),
            ..Default::default()
        };
        let html = super::render_oauth_page_with(&strings, "t", "m", true);
        assert!(!html.contains("<script>"));
        assert!(html.contains("<html lang=\"en&quot;&gt;&lt;script&gt;"));
    }

    #[cfg(desktop)]
    #[test]
    fn oauth_page_omits_technical_error_details() {
        let html = render_oauth_page(
            "OAuth-Rückruf ungültig",
            "Die Rückleitung ist fehlgeschlagen.",
            false,
        );

        assert!(html.contains("class=\"outcome error\""));
        assert!(!html.contains("class=\"detail\""));
    }
}
