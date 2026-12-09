mod credentials;
mod refresh;
pub use credentials::OAuthCredentials;
pub use refresh::{
    fresh_account_config, fresh_account_config_for_provider, refresh_account_config,
    refresh_account_config_reporting, RecordedOAuthError, RefreshOutcome,
};

use base64::Engine;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const GOOGLE_MAIL_SCOPE: &str = "https://www.googleapis.com/auth/gmail.modify";
pub const GOOGLE_CONTACTS_SCOPE: &str = "https://www.googleapis.com/auth/contacts.readonly";
/// Create, change and delete contacts. Requested on its own, when someone first
/// edits a Google contact, so accounts that only read their address book are
/// never asked.
pub const GOOGLE_CONTACTS_WRITE_SCOPE: &str = "https://www.googleapis.com/auth/contacts";
pub const GOOGLE_OTHER_CONTACTS_SCOPE: &str =
    "https://www.googleapis.com/auth/contacts.other.readonly";
pub const GOOGLE_CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.readonly";
/// Create, change and delete events. Requested on its own, later than the
/// read grant, so accounts that only mirror their calendar are never asked.
pub const GOOGLE_CALENDAR_WRITE_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events";
/// Read and write the signed-in user's Outlook calendars. Requested only when
/// someone connects the calendar, so a mail-only sign-in never asks for it.
pub const OUTLOOK_CALENDAR_SCOPE: &str = "https://graph.microsoft.com/Calendars.ReadWrite";

/// Write access to Outlook contacts; replaces `Contacts.Read` once granted.
pub const OUTLOOK_CONTACTS_WRITE_SCOPE: &str = "https://graph.microsoft.com/Contacts.ReadWrite";
/// Create and delete the signed-in user's Gmail filters. Requested only when
/// someone turns on server rules for the account.
pub const GOOGLE_SETTINGS_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
/// Read and write Outlook mailbox settings, which hold the inbox rules.
pub const OUTLOOK_RULES_SCOPE: &str = "https://graph.microsoft.com/MailboxSettings.ReadWrite";

/// Scopes every Outlook sign-in asks for: identity, refresh, mail and contacts.
const OUTLOOK_BASE_SCOPES: [&str; 7] = [
    "openid",
    "email",
    "profile",
    "offline_access",
    "https://graph.microsoft.com/Contacts.Read",
    "https://graph.microsoft.com/Mail.ReadWrite",
    "https://graph.microsoft.com/Mail.Send",
];

/// What a mail account cannot work without.
const OUTLOOK_MAIL_SCOPES: [&str; 2] = [
    "https://graph.microsoft.com/Mail.ReadWrite",
    "https://graph.microsoft.com/Mail.Send",
];

/// Message key for credentials that changed under the caller. Reloading the
/// account resolves it; nothing about the server or the sign-in is wrong.
pub const OAUTH_RELOAD_REQUIRED: &str = "backend.errors.oauthReloadRequired";

/// Starts the diagnostic for a token endpoint that answered with an error
/// status; the status and the endpoint's body follow.
const OAUTH_REFRESH_REJECTED: &str = "oauth refresh failed with status ";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OAuthPurpose {
    #[default]
    Mail,
    Contacts,
    Calendar,
    /// Calendar write access on top of the read grant.
    #[serde(rename = "calendar_write")]
    CalendarWrite,
    /// Contact write access on top of the read grant.
    #[serde(rename = "contacts_write")]
    ContactsWrite,
    /// Server-side rules: Gmail filters, Outlook inbox rules.
    Rules,
}

/// One optional permission. A new purpose is an enum variant and a row here.
struct OptionalGrant {
    purpose: OAuthPurpose,
    name: &'static str,
    /// Google scopes to request, and the ones the consent must come back with.
    google: &'static [&'static str],
    google_required: &'static [&'static str],
    /// A broader Google scope that covers the feature on its own.
    google_implied_by: Option<&'static str>,
    /// Empty where Outlook's mail sign-in already covers the feature.
    outlook: &'static [&'static str],
    denied: &'static str,
}

const OPTIONAL_GRANTS: &[OptionalGrant] = &[
    OptionalGrant {
        purpose: OAuthPurpose::Contacts,
        name: "contacts",
        google: &[GOOGLE_CONTACTS_SCOPE],
        google_required: &[GOOGLE_CONTACTS_SCOPE],
        google_implied_by: Some(GOOGLE_CONTACTS_WRITE_SCOPE),
        outlook: &[],
        denied: "backend.errors.oauthContactsPermissionRequired",
    },
    OptionalGrant {
        purpose: OAuthPurpose::ContactsWrite,
        name: "contacts_write",
        google: &[GOOGLE_CONTACTS_SCOPE, GOOGLE_CONTACTS_WRITE_SCOPE],
        google_required: &[GOOGLE_CONTACTS_WRITE_SCOPE],
        google_implied_by: None,
        outlook: &[OUTLOOK_CONTACTS_WRITE_SCOPE],
        denied: "backend.errors.oauthContactsWritePermissionRequired",
    },
    OptionalGrant {
        purpose: OAuthPurpose::Calendar,
        name: "calendar",
        google: &[GOOGLE_CALENDAR_SCOPE],
        google_required: &[GOOGLE_CALENDAR_SCOPE],
        google_implied_by: Some(GOOGLE_CALENDAR_WRITE_SCOPE),
        outlook: &[OUTLOOK_CALENDAR_SCOPE],
        denied: "backend.errors.oauthCalendarPermissionRequired",
    },
    // Writing needs the events grant, and the mirror that shows the result
    // needs the read grant: a consent that unticked either is not accepted.
    OptionalGrant {
        purpose: OAuthPurpose::CalendarWrite,
        name: "calendar_write",
        google: &[GOOGLE_CALENDAR_SCOPE, GOOGLE_CALENDAR_WRITE_SCOPE],
        google_required: &[GOOGLE_CALENDAR_SCOPE, GOOGLE_CALENDAR_WRITE_SCOPE],
        google_implied_by: None,
        outlook: &[OUTLOOK_CALENDAR_SCOPE],
        denied: "backend.errors.oauthCalendarPermissionRequired",
    },
    OptionalGrant {
        purpose: OAuthPurpose::Rules,
        name: "rules",
        google: &[GOOGLE_SETTINGS_SCOPE],
        google_required: &[GOOGLE_SETTINGS_SCOPE],
        google_implied_by: None,
        outlook: &[OUTLOOK_RULES_SCOPE],
        denied: "backend.errors.oauthRulesPermissionRequired",
    },
];

impl OAuthPurpose {
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        let name = value.unwrap_or("mail");
        if name == "mail" {
            return Ok(Self::Mail);
        }
        OPTIONAL_GRANTS
            .iter()
            .find(|grant| grant.name == name)
            .map(|grant| grant.purpose)
            .ok_or_else(|| "unsupported OAuth purpose".into())
    }

    /// The wire name; `parse` reads it back.
    pub fn name(self) -> &'static str {
        self.grant().map_or("mail", |grant| grant.name)
    }

    /// Whether a flow with `provider` can ask for this on top of mail.
    pub fn needs_consent(self, provider: OAuthProvider) -> bool {
        self.grant().is_none_or(|grant| match provider {
            OAuthProvider::Gmail => !grant.google.is_empty(),
            OAuthProvider::Outlook => !grant.outlook.is_empty(),
        })
    }

    /// Whether `scopes`, as the provider reported them, cover this purpose.
    pub fn granted_by(self, provider: OAuthProvider, scopes: &[String]) -> bool {
        let Some(grant) = self.grant() else {
            return true;
        };
        match provider {
            OAuthProvider::Gmail => {
                let has = |required: &str| scopes.iter().any(|scope| scope == required);
                grant.google_implied_by.is_some_and(has)
                    || grant.google_required.iter().all(|scope| has(scope))
            }
            OAuthProvider::Outlook => {
                let joined = scopes.join(" ");
                grant
                    .outlook
                    .iter()
                    .all(|scope| outlook_scope_in(Some(&joined), scope) == Some(true))
            }
        }
    }

    fn grant(self) -> Option<&'static OptionalGrant> {
        OPTIONAL_GRANTS.iter().find(|grant| grant.purpose == self)
    }
}

/// The authorization request must survive a process exit alongside its PKCE verifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthGrantRequest {
    /// The permission the flow fails without.
    pub purpose: OAuthPurpose,
    /// Permissions asked for together; each one may be declined.
    #[serde(default)]
    pub optional: Vec<OAuthPurpose>,
    pub scopes: Vec<String>,
}

impl OAuthGrantRequest {
    /// Whether the flow adds to a connected account rather than signing in.
    pub fn adds_access(&self) -> bool {
        self.purpose != OAuthPurpose::Mail || !self.optional.is_empty()
    }
}

/// Native Google clients cannot use incremental authorization. Repeat the mail
/// permission and existing optional grants explicitly, then add the chosen features.
pub fn configure_google_grants(
    config: &mut OAuthClientConfig,
    purposes: &[OAuthPurpose],
    previous: Option<&StoredOAuthConfig>,
) {
    config.scopes = vec![GOOGLE_MAIL_SCOPE];
    let previous_scopes = previous
        .filter(|stored| stored.client_id.as_deref() == Some(&config.client_id))
        .and_then(|stored| stored.scope.as_deref())
        .unwrap_or_default();
    let known = OPTIONAL_GRANTS
        .iter()
        .flat_map(|grant| grant.google.iter().copied())
        .chain([GOOGLE_OTHER_CONTACTS_SCOPE]);
    for scope in known {
        let granted = previous_scopes
            .split_whitespace()
            .any(|granted| granted == scope);
        let wanted = purposes
            .iter()
            .filter_map(|purpose| purpose.grant())
            .any(|grant| grant.google.contains(&scope));
        if (granted || wanted) && !config.scopes.contains(&scope) {
            config.scopes.push(scope);
        }
    }
}

/// The Outlook counterpart of [`configure_google_grants`]. Microsoft could add
/// a permission incrementally, but a reconnect for mail that left out a granted
/// calendar would hand back a token without it, so granted extras are repeated.
pub fn configure_outlook_grants(
    config: &mut OAuthClientConfig,
    purposes: &[OAuthPurpose],
    previous: Option<&StoredOAuthConfig>,
) {
    config.scopes = OUTLOOK_BASE_SCOPES.to_vec();
    let previous_scopes = previous
        .filter(|stored| stored.client_id.as_deref() == Some(&config.client_id))
        .and_then(|stored| stored.scope.as_deref());
    for scope in OPTIONAL_GRANTS
        .iter()
        .flat_map(|grant| grant.outlook.iter().copied())
    {
        let granted = outlook_scope_in(previous_scopes, scope) == Some(true);
        let wanted = purposes
            .iter()
            .filter_map(|purpose| purpose.grant())
            .any(|grant| grant.outlook.contains(&scope));
        if (granted || wanted) && !config.scopes.contains(&scope) {
            config.scopes.push(scope);
        }
    }
}

/// Microsoft reports Graph permissions with or without their resource prefix
/// (`Calendars.ReadWrite` or `https://graph.microsoft.com/Calendars.ReadWrite`)
/// and in whatever case the app registration spells them.
fn outlook_scope_in(scopes: Option<&str>, required: &str) -> Option<bool> {
    let bare = |scope: &str| {
        scope
            .rsplit_once('/')
            .map_or(scope, |(_, name)| name)
            .to_ascii_lowercase()
    };
    let required = bare(required);
    scopes.map(|scopes| {
        scopes
            .split_whitespace()
            .any(|scope| bare(scope) == required)
    })
}

/// Whether the stored Outlook token carries `required`. Unlike Google, a token
/// that recorded no scopes counts as a denial: Outlook calendar access was
/// never requested before it was introduced, so no such token can hold it.
pub fn outlook_scope_granted(config_json: &str, required: &str) -> bool {
    load_stored_oauth(config_json)
        .ok()
        .and_then(|stored| outlook_scope_in(stored.scope.as_deref(), required))
        .unwrap_or(false)
}

/// RFC 6749 §5.1: a token response may leave out `scope` only when it granted
/// what was requested, so that is what gets recorded.
fn record_requested_when_omitted(token: &mut OAuthTokenPayload, request: &OAuthGrantRequest) {
    if token.scope.is_none() {
        token.scope = Some(request.scopes.join(" "));
    }
}

/// A consent that adds access must still hold the whole mail permission, or it
/// would replace working credentials with ones that cannot send. Plain mail
/// sign-ins keep their scopes as Microsoft returned them.
pub fn validate_outlook_grant(
    token: &mut OAuthTokenPayload,
    request: &OAuthGrantRequest,
) -> Result<(), &'static str> {
    record_requested_when_omitted(token, request);
    let has = |required: &str| outlook_scope_in(token.scope.as_deref(), required) == Some(true);
    if request.adds_access() && !OUTLOOK_MAIL_SCOPES.iter().all(|scope| has(scope)) {
        return Err("backend.errors.oauthMailPermissionRequired");
    }
    match request.purpose.grant() {
        Some(grant) if !grant.outlook.iter().all(|scope| has(scope)) => Err(grant.denied),
        _ => Ok(()),
    }
}

pub fn granted_scopes(scope: Option<&str>) -> Option<Vec<String>> {
    scope.map(|scopes| scopes.split_whitespace().map(str::to_owned).collect())
}

/// None means an older token did not record its grants; Some(false) is a known denial.
pub fn google_scope_granted(config_json: &str, required: &str) -> Option<bool> {
    let stored = load_stored_oauth(config_json).ok()?;
    let scopes = stored.scope?;
    Some(scopes.split_whitespace().any(|scope| scope == required))
}

/// Whether the stored grant lets the calendar be read: `calendar.readonly`, or
/// `calendar.events`, which a consent that dropped the read scope still holds.
/// `None`: an older token that did not record its grants.
pub fn google_calendar_read_granted(config_json: &str) -> Option<bool> {
    let stored = load_stored_oauth(config_json).ok()?;
    let scopes = stored.scope?;
    Some(
        scopes
            .split_whitespace()
            .any(|scope| scope == GOOGLE_CALENDAR_SCOPE || scope == GOOGLE_CALENDAR_WRITE_SCOPE),
    )
}

/// Whether the stored Google grant lets us read contacts: the read-only scope
/// or the full one. None means an older token did not record its grants.
pub fn google_contacts_read_granted(config_json: &str) -> Option<bool> {
    let stored = load_stored_oauth(config_json).ok()?;
    let scopes = stored.scope?;
    Some(
        scopes
            .split_whitespace()
            .any(|scope| scope == GOOGLE_CONTACTS_SCOPE || scope == GOOGLE_CONTACTS_WRITE_SCOPE),
    )
}

pub fn validate_google_grant(
    token: &mut OAuthTokenPayload,
    request: &OAuthGrantRequest,
) -> Result<(), &'static str> {
    record_requested_when_omitted(token, request);
    let scopes = token.scope.as_deref().unwrap_or_default();
    let has = |required: &str| scopes.split_whitespace().any(|scope| scope == required);
    if !has(GOOGLE_MAIL_SCOPE) && !has("https://mail.google.com/") {
        return Err("backend.errors.oauthMailPermissionRequired");
    }
    match request.purpose.grant() {
        Some(grant) if !grant.google_required.iter().all(|scope| has(scope)) => Err(grant.denied),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Copy)]
pub enum OAuthProvider {
    Gmail,
    Outlook,
}

#[derive(Clone)]
pub struct OAuthClientConfig {
    pub provider: OAuthProvider,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: Vec<&'static str>,
}
crate::impl_redacted_debug!(OAuthClientConfig { provider, client_id, redirect_uri, auth_url, token_url, scopes; secret: client_secret });

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthTokenPayload {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_type: Option<String>,
    pub scope: Option<String>,
    pub expires_at: Option<String>,
}
crate::impl_redacted_debug!(OAuthTokenPayload { token_type, scope, expires_at; secret: access_token, refresh_token });

#[derive(Debug, Clone)]
pub struct OAuthIdentity {
    pub email: String,
    pub display_name: Option<String>,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    token_type: Option<String>,
    scope: Option<String>,
    expires_in: Option<i64>,
}
crate::impl_redacted_debug!(OAuthTokenResponse { token_type, scope, expires_in; secret: access_token, refresh_token });

#[derive(Debug, Deserialize)]
struct GoogleMailProfileResponse {
    #[serde(rename = "emailAddress")]
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphMeResponse {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    mail: Option<String>,
    #[serde(rename = "userPrincipalName")]
    user_principal_name: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct StoredOAuthConfig {
    pub provider: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_uri: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub token_type: Option<String>,
    pub scope: Option<String>,
    pub expires_at: Option<String>,
    /// When these credentials were last established. Not the token expiry:
    /// a poll uses it to tell a finished flow from one still under way.
    pub connected_at: Option<String>,
}
crate::impl_redacted_debug!(StoredOAuthConfig { provider, client_id, redirect_uri, token_type, scope, expires_at, connected_at; secret: client_secret, access_token, refresh_token });

#[derive(Debug, Clone, Deserialize)]
struct AccountOAuthSnapshot {
    oauth: Option<StoredOAuthConfig>,
}

impl OAuthProvider {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "gmail" => Ok(Self::Gmail),
            "outlook" => Ok(Self::Outlook),
            _ => Err(format!("unsupported oauth provider: {value}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::Outlook => "outlook",
        }
    }

    /// A redirect URI someone set explicitly, which outranks anything derived.
    pub fn configured_redirect_uri(self) -> Option<String> {
        match self {
            Self::Gmail => optional_env("SATCHEL_GMAIL_REDIRECT_URI"),
            Self::Outlook => optional_env("SATCHEL_OUTLOOK_REDIRECT_URI"),
        }
    }

    pub fn load_config(self) -> Result<OAuthClientConfig, String> {
        match self {
            Self::Gmail => Ok(self.build_config(
                required_env("SATCHEL_GMAIL_CLIENT_ID")?,
                optional_env("SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET")
                    .or_else(|| optional_env("SATCHEL_GMAIL_CLIENT_SECRET")),
                optional_env("SATCHEL_GMAIL_REDIRECT_URI").unwrap_or_else(default_redirect_uri),
            )),
            Self::Outlook => Ok(self.build_config(
                required_env("SATCHEL_OUTLOOK_CLIENT_ID")?,
                optional_env("SATCHEL_OUTLOOK_CLIENT_SECRET"),
                optional_env("SATCHEL_OUTLOOK_REDIRECT_URI").unwrap_or_else(default_redirect_uri),
            )),
        }
    }

    fn load_config_for_stored(
        self,
        stored: &StoredOAuthConfig,
    ) -> Result<OAuthClientConfig, String> {
        let client_id = stored
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| match self {
                Self::Gmail => optional_env("SATCHEL_GMAIL_CLIENT_ID"),
                Self::Outlook => optional_env("SATCHEL_OUTLOOK_CLIENT_ID"),
            })
            .ok_or_else(|| match self {
                Self::Gmail => "missing SATCHEL_GMAIL_CLIENT_ID".to_string(),
                Self::Outlook => "missing SATCHEL_OUTLOOK_CLIENT_ID".to_string(),
            })?;

        let client_secret = stored
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| match self {
                Self::Gmail => optional_env("SATCHEL_GMAIL_CLIENT_SECRET").or_else(|| {
                    // Existing refresh tokens belong to their original client.
                    // Never attach a replacement registration's credential.
                    (optional_env("SATCHEL_GMAIL_CLIENT_ID").as_deref() == Some(client_id.as_str()))
                        .then(|| optional_env("SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET"))
                        .flatten()
                }),
                Self::Outlook => optional_env("SATCHEL_OUTLOOK_CLIENT_SECRET"),
            });

        let redirect_uri = stored
            .redirect_uri
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| match self {
                Self::Gmail => optional_env("SATCHEL_GMAIL_REDIRECT_URI"),
                Self::Outlook => optional_env("SATCHEL_OUTLOOK_REDIRECT_URI"),
            })
            .unwrap_or_else(default_redirect_uri);

        Ok(self.build_config(client_id, client_secret, redirect_uri))
    }

    fn build_config(
        self,
        client_id: String,
        client_secret: Option<String>,
        redirect_uri: String,
    ) -> OAuthClientConfig {
        match self {
            Self::Gmail => OAuthClientConfig {
                provider: self,
                client_id,
                client_secret,
                redirect_uri,
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token_url: token_endpoint(self, "https://oauth2.googleapis.com/token"),
                scopes: vec![GOOGLE_MAIL_SCOPE],
            },
            Self::Outlook => OAuthClientConfig {
                provider: self,
                client_id,
                client_secret,
                redirect_uri,
                auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
                token_url: token_endpoint(
                    self,
                    "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                ),
                scopes: OUTLOOK_BASE_SCOPES.to_vec(),
            },
        }
    }
}

/// Token endpoint of `provider`. Debug builds read an override for local
/// provider fixtures; release builds always use the provider's own endpoint.
fn token_endpoint(provider: OAuthProvider, default: &str) -> String {
    let key = match provider {
        OAuthProvider::Gmail => "SATCHEL_GMAIL_TOKEN_URL",
        OAuthProvider::Outlook => "SATCHEL_OUTLOOK_TOKEN_URL",
    };
    crate::utils::environment::debug_env(key)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn required_env(key: &str) -> Result<String, String> {
    optional_env(key).ok_or_else(|| format!("missing {key}"))
}

fn optional_env(key: &str) -> Option<String> {
    crate::utils::environment::debug_env(key)
        .or_else(|| compiled_env(key).map(str::to_string))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Public client configuration compiled by `build.rs`; release ignores runtime overrides.
///
/// `option_env!` takes a literal, so the keys are spelled out rather than
/// looked up. They match `BAKED_KEYS` in the build script.
fn compiled_env(key: &str) -> Option<&'static str> {
    match key {
        "SATCHEL_GMAIL_CLIENT_ID" => option_env!("SATCHEL_GMAIL_CLIENT_ID"),
        "SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET" => option_env!("SATCHEL_GMAIL_DESKTOP_CLIENT_SECRET"),
        "SATCHEL_GMAIL_REDIRECT_URI" => option_env!("SATCHEL_GMAIL_REDIRECT_URI"),
        "SATCHEL_OUTLOOK_CLIENT_ID" => option_env!("SATCHEL_OUTLOOK_CLIENT_ID"),
        "SATCHEL_OUTLOOK_REDIRECT_URI" => option_env!("SATCHEL_OUTLOOK_REDIRECT_URI"),
        _ => None,
    }
}

fn default_redirect_uri() -> String {
    loopback_redirect_uri(DEFAULT_LOOPBACK_PORT)
}

/// Port used when nothing pins one, and by the paths where the redirect URI is
/// carried but never sent — the refresh grant does not include it.
pub const DEFAULT_LOOPBACK_PORT: u16 = 8765;

/// The loopback address the callback listener answers on.
///
/// RFC 8252 asks native clients to take an ephemeral port from the operating
/// system for each authorization request, and requires authorization servers to
/// accept any port for a loopback redirect. A fixed port is a door another app
/// on the machine can sit on first — PKCE keeps it from spending the code it
/// would catch, but the standard's answer is simply not to offer the door.
pub fn loopback_redirect_uri(port: u16) -> String {
    format!("http://127.0.0.1:{port}/oauth/callback")
}

/// The custom scheme a phone gets its authorization code back on.
///
/// Mirrors `CALLBACK_SCHEME`/`CALLBACK_HOST`/`CALLBACK_PATH` in
/// `src/utils/mobileOAuth.ts` and the `plugins.deep-link` registration in
/// `tauri.conf.json`; all three have to name the same URI.
pub const MOBILE_REDIRECT_URI: &str = "de.tbuck.satchel://oauth/callback";

/// How a build receives the authorization code the provider sends back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthPlatform {
    /// Serves the callback itself, on a loopback socket it owns.
    Desktop,
    /// Has the operating system hand the callback over as a deep link.
    Mobile,
}

/// The address the provider is told to redirect to.
///
/// Mobile defaults to the registered custom scheme, which the system delivers
/// even after a process restart. An explicit loopback registration instead
/// needs the callback listener to remain alive while the browser is open.
///
/// An explicitly configured URI wins over both: whoever set it registered
/// exactly that address with their provider, and silently sending a different
/// one earns a `redirect_uri_mismatch`.
pub fn redirect_uri_for(platform: OAuthPlatform, configured: Option<&str>, port: u16) -> String {
    if let Some(configured) = configured.map(str::trim).filter(|uri| !uri.is_empty()) {
        return configured.to_string();
    }
    match platform {
        OAuthPlatform::Desktop => loopback_redirect_uri(port),
        OAuthPlatform::Mobile => MOBILE_REDIRECT_URI.to_string(),
    }
}

/// The port a pinned redirect URI insists on, if it pins a loopback one.
///
/// Someone who has registered a fixed port with their provider must keep
/// getting it; only an unconfigured flow is free to take what the OS offers.
pub fn pinned_loopback_port(uri: &str) -> Option<u16> {
    let url = reqwest::Url::parse(uri).ok()?;
    if url.scheme() != "http" {
        return None;
    }
    match url.host_str()? {
        "127.0.0.1" | "localhost" | "[::1]" => url.port(),
        _ => None,
    }
}

pub fn generate_state() -> String {
    format!("st-{}", uuid::Uuid::new_v4())
}

pub fn generate_code_verifier() -> String {
    format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4()).replace('-', "")
}

pub fn code_challenge_s256(code_verifier: &str) -> String {
    let digest = Sha256::digest(code_verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

pub fn build_authorization_url(
    config: &OAuthClientConfig,
    state: &str,
    code_challenge: &str,
) -> Result<String, String> {
    let mut url = Url::parse(&config.auth_url).map_err(|err| err.to_string())?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("client_id", &config.client_id);
        query.append_pair("redirect_uri", &config.redirect_uri);
        query.append_pair("response_type", "code");
        query.append_pair("scope", &config.scopes.join(" "));
        query.append_pair("state", state);
        query.append_pair("code_challenge", code_challenge);
        query.append_pair("code_challenge_method", "S256");

        match config.provider {
            OAuthProvider::Gmail => {
                query.append_pair("access_type", "offline");
                query.append_pair("prompt", "consent");
            }
            OAuthProvider::Outlook => {
                query.append_pair("response_mode", "query");
            }
        }
    }
    Ok(url.to_string())
}

pub async fn exchange_code_for_token(
    config: &OAuthClientConfig,
    code: &str,
    code_verifier: &str,
) -> Result<OAuthTokenPayload, String> {
    let client = crate::utils::http::client();

    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", config.redirect_uri.clone()),
        ("client_id", config.client_id.clone()),
        ("code_verifier", code_verifier.to_string()),
    ];

    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret.clone()));
    }

    let response = client
        .post(&config.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|err| format!("oauth token request failed: {err}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "oauth token exchange failed with status {}: {}",
            status, body
        ));
    }

    let token: OAuthTokenResponse = response
        .json()
        .await
        .map_err(|err| format!("oauth token parse failed: {err}"))?;

    let expires_at = token
        .expires_in
        .map(|seconds| (chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339());

    Ok(OAuthTokenPayload {
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        token_type: token.token_type,
        scope: token.scope,
        expires_at,
    })
}

pub async fn fetch_identity(
    provider: OAuthProvider,
    access_token: &str,
) -> Result<OAuthIdentity, String> {
    let client = crate::utils::http::client();

    match provider {
        OAuthProvider::Gmail => {
            let response = client
                .get("https://gmail.googleapis.com/gmail/v1/users/me/profile")
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|err| format!("gmail userinfo request failed: {err}"))?;

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                return Err(format!(
                    "gmail userinfo request failed with status {status}: {body}"
                ));
            }

            let payload: GoogleMailProfileResponse = response
                .json()
                .await
                .map_err(|err| format!("gmail userinfo parse failed: {err}"))?;

            let email = payload
                .email
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "gmail userinfo missing email".to_string())?;

            Ok(OAuthIdentity {
                email,
                display_name: None,
            })
        }
        OAuthProvider::Outlook => {
            let response = client
                .get("https://graph.microsoft.com/v1.0/me?$select=displayName,mail,userPrincipalName")
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|err| format!("outlook profile request failed: {err}"))?;

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                return Err(format!(
                    "outlook profile request failed with status {status}: {body}"
                ));
            }

            let payload: GraphMeResponse = response
                .json()
                .await
                .map_err(|err| format!("outlook profile parse failed: {err}"))?;

            let email = payload
                .mail
                .or(payload.user_principal_name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "outlook profile missing email".to_string())?;

            Ok(OAuthIdentity {
                email,
                display_name: payload
                    .display_name
                    .filter(|value| !value.trim().is_empty()),
            })
        }
    }
}

pub fn load_stored_oauth(config_json: &str) -> Result<StoredOAuthConfig, String> {
    let snapshot = serde_json::from_str::<AccountOAuthSnapshot>(config_json)
        .map_err(|err| format!("invalid oauth config JSON: {err}"))?;
    snapshot
        .oauth
        .ok_or_else(|| "missing oauth config for account".to_string())
}

pub async fn access_token_from_account_config(
    provider: OAuthProvider,
    config_json: &crate::accounts::AccountConfig,
) -> crate::sync::errors::SyncResult<String> {
    let stored =
        load_stored_oauth(config_json).map_err(crate::sync::errors::SyncError::Permanent)?;
    if stored
        .provider
        .as_deref()
        .is_some_and(|stored| !stored.eq_ignore_ascii_case(provider.as_str()))
    {
        return Err(crate::sync::errors::SyncError::Transient(
            OAUTH_RELOAD_REQUIRED.into(),
        ));
    }
    let access_token = stored
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    if let Some(token) = access_token {
        let not_expired = oauth_token_is_fresh(&stored);

        if not_expired {
            return Ok(token);
        }
    }

    // A detached snapshot cannot save a rotated refresh token or detect a
    // reconnect. Work that outlives its token holds `OAuthCredentials::stored`.
    Err(crate::sync::errors::SyncError::Transient(
        OAUTH_RELOAD_REQUIRED.into(),
    ))
}

async fn ensure_fresh_account_config(
    provider: OAuthProvider,
    config_json: &crate::accounts::AccountConfig,
) -> crate::sync::errors::SyncResult<Option<String>> {
    use crate::sync::errors::SyncError;
    let stored = load_stored_oauth(config_json).map_err(SyncError::Permanent)?;
    if stored
        .provider
        .as_deref()
        .is_some_and(|stored| !stored.eq_ignore_ascii_case(provider.as_str()))
    {
        return Err(SyncError::Transient(OAUTH_RELOAD_REQUIRED.into()));
    }
    if oauth_token_is_fresh(&stored) {
        return Ok(None);
    }
    let refresh_token = stored
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SyncError::Permanent("missing oauth refresh token".into()))?;
    let config = provider
        .load_config_for_stored(&stored)
        .map_err(SyncError::Permanent)?;
    // The HTTP adapter still returns third-party diagnostics. Classify once
    // here; callers retain the resulting variant through their retry decision.
    let refreshed = refresh_access_token(&config, refresh_token)
        .await
        .map_err(SyncError::from_message)?;
    Ok(Some(
        merge_token_into_config(config_json, provider, &refreshed).map_err(SyncError::Permanent)?,
    ))
}

pub fn merge_token_into_config(
    config_json: &str,
    provider: OAuthProvider,
    token: &OAuthTokenPayload,
) -> Result<String, String> {
    let stored = load_stored_oauth(config_json).ok();
    let client = match stored.as_ref() {
        Some(stored) => provider.load_config_for_stored(stored)?,
        None => provider.load_config()?,
    };
    merge_authorized_token_into_config(config_json, &client, token)
}

/// Save tokens against the client that actually authorized them. Refresh uses
/// the stored client; reconnect uses the current flow's client configuration.
pub fn merge_authorized_token_into_config(
    config_json: &str,
    client: &OAuthClientConfig,
    token: &OAuthTokenPayload,
) -> Result<String, String> {
    let mut config = serde_json::from_str::<Value>(config_json)
        .unwrap_or_else(|_| Value::Object(Default::default()));
    if !config.is_object() {
        config = Value::Object(Default::default());
    }

    let stored = load_stored_oauth(config_json).ok();
    let same_client = stored
        .as_ref()
        .filter(|oauth| oauth.client_id.as_deref() == Some(client.client_id.as_str()));
    let refresh_token = token
        .refresh_token
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| same_client.and_then(|oauth| oauth.refresh_token.clone()));
    let scope = token
        .scope
        .clone()
        .or_else(|| same_client.and_then(|oauth| oauth.scope.clone()));
    // No `client_secret`: it would ride along into every backup and platform
    // export. The provider config still carries one where a deployment set it.
    config["oauth"] = serde_json::json!({
        "provider": client.provider.as_str(),
        "client_id": client.client_id,
        "redirect_uri": client.redirect_uri,
        "access_token": token.access_token,
        "refresh_token": refresh_token,
        "token_type": token.token_type,
        "scope": scope,
        "expires_at": token.expires_at,
        "connected_at": chrono::Utc::now().to_rfc3339()
    });

    Ok(config.to_string())
}

async fn refresh_access_token(
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthTokenPayload, String> {
    let client = crate::utils::http::client();
    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", config.client_id.clone()),
    ];

    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret.clone()));
    }

    let response = client
        .post(&config.token_url)
        .form(&form)
        .send()
        .await
        .map_err(|err| format!("oauth refresh request failed: {err}"))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!("{OAUTH_REFRESH_REJECTED}{status}: {body}"));
    }

    let token: OAuthTokenResponse = response
        .json()
        .await
        .map_err(|err| format!("oauth refresh parse failed: {err}"))?;

    let expires_at = token
        .expires_in
        .map(|seconds| (chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339());

    Ok(OAuthTokenPayload {
        access_token: token.access_token,
        refresh_token: token
            .refresh_token
            .or_else(|| Some(refresh_token.to_string())),
        token_type: token.token_type,
        scope: token.scope,
        expires_at,
    })
}

fn parse_rfc3339(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&chrono::Utc))
}

/// How long a served access token must still be valid. Gmail and Graph
/// requests keep their token through every rate-limit retry, which can wait
/// several minutes; a token served with less left expires under the request.
/// Renewing this early costs nothing extra: one refresh per token lifetime.
pub const ACCESS_TOKEN_RENEWAL_MARGIN: std::time::Duration = std::time::Duration::from_secs(5 * 60);

pub fn oauth_config_has_fresh_access_token(config_json: &str) -> bool {
    load_stored_oauth(config_json)
        .map(|stored| oauth_token_is_fresh(&stored))
        .unwrap_or(false)
}

fn oauth_token_is_fresh(stored: &StoredOAuthConfig) -> bool {
    stored
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
        && stored
            .expires_at
            .as_deref()
            .and_then(parse_rfc3339)
            .map(|expires_at| {
                chrono::Duration::from_std(ACCESS_TOKEN_RENEWAL_MARGIN)
                    .is_ok_and(|margin| expires_at > chrono::Utc::now() + margin)
            })
            .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_renewal_margin_outlasts_the_longest_wait_of_one_request() {
        use crate::providers::gmail::{MAX_RATE_LIMIT_WAIT, RATE_LIMIT_ATTEMPTS};
        // Gmail and Graph requests reuse their token across every rate-limit
        // retry. A token served with less left would expire before the last one.
        assert!(ACCESS_TOKEN_RENEWAL_MARGIN >= MAX_RATE_LIMIT_WAIT * RATE_LIMIT_ATTEMPTS as u32);
        // Bounded, so an hour-long token is still refreshed about once an hour.
        assert!(ACCESS_TOKEN_RENEWAL_MARGIN <= std::time::Duration::from_secs(10 * 60));
        let expiring_in = |seconds: i64| {
            serde_json::json!({"oauth": {
                "access_token": "access",
                "expires_at": (chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339()
            }})
            .to_string()
        };
        let margin = ACCESS_TOKEN_RENEWAL_MARGIN.as_secs() as i64;
        assert!(!oauth_config_has_fresh_access_token(&expiring_in(
            margin - 30
        )));
        assert!(oauth_config_has_fresh_access_token(&expiring_in(
            margin + 30
        )));
    }

    #[test]
    fn gmail_sign_in_requests_one_mail_permission_without_identity_scopes() {
        let config = OAuthProvider::Gmail.build_config(
            "desktop-client".into(),
            None,
            loopback_redirect_uri(49152),
        );
        let url =
            Url::parse(&build_authorization_url(&config, "state", "challenge").unwrap()).unwrap();
        let scopes = url
            .query_pairs()
            .find(|(key, _)| key == "scope")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(scopes, "https://www.googleapis.com/auth/gmail.modify");
    }

    #[test]
    fn optional_google_grants_preserve_same_client_features_without_requesting_identity() {
        let mut client =
            OAuthProvider::Gmail.build_config("desktop".into(), None, loopback_redirect_uri(1));
        let stored = load_stored_oauth(&serde_json::json!({"oauth": {
            "client_id": "desktop", "scope": format!("openid email profile {GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_SCOPE}")
        }}).to_string()).unwrap();
        configure_google_grants(&mut client, &[OAuthPurpose::Contacts], Some(&stored));
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CONTACTS_SCOPE,
                GOOGLE_CALENDAR_SCOPE
            ]
        );
        let url = build_authorization_url(&client, "state", "challenge").unwrap();
        assert!(!url.contains("include_granted_scopes"));
        configure_google_grants(&mut client, &[OAuthPurpose::Mail], Some(&stored));
        assert_eq!(client.scopes, [GOOGLE_MAIL_SCOPE, GOOGLE_CALENDAR_SCOPE]);
        client.client_id = "replacement".into();
        configure_google_grants(&mut client, &[OAuthPurpose::Contacts], Some(&stored));
        assert_eq!(client.scopes, [GOOGLE_MAIL_SCOPE, GOOGLE_CONTACTS_SCOPE]);
    }

    #[test]
    fn partial_google_consent_requires_mail_and_the_selected_feature() {
        let request = OAuthGrantRequest {
            purpose: OAuthPurpose::Calendar,
            optional: Vec::new(),
            scopes: vec![GOOGLE_MAIL_SCOPE.into(), GOOGLE_CALENDAR_SCOPE.into()],
        };
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: None,
            token_type: None,
            scope: Some(GOOGLE_CALENDAR_SCOPE.into()),
            expires_at: None,
        };
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthMailPermissionRequired")
        );
        token.scope = Some(GOOGLE_MAIL_SCOPE.into());
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthCalendarPermissionRequired")
        );
        token.scope = None;
        assert_eq!(validate_google_grant(&mut token, &request), Ok(()));
        assert_eq!(token.scope, Some(request.scopes.join(" ")));
        // Retained optional permissions can be declined without breaking mail.
        let mail = OAuthGrantRequest {
            purpose: OAuthPurpose::Mail,
            ..request
        };
        token.scope = Some(GOOGLE_MAIL_SCOPE.into());
        assert_eq!(validate_google_grant(&mut token, &mail), Ok(()));
    }

    #[test]
    fn outlook_calendar_access_is_requested_only_when_connected_or_already_granted() {
        let mut client =
            OAuthProvider::Outlook.build_config("desktop".into(), None, loopback_redirect_uri(1));
        assert!(!client.scopes.contains(&OUTLOOK_CALENDAR_SCOPE));
        configure_outlook_grants(&mut client, &[OAuthPurpose::Mail], None);
        assert!(!client.scopes.contains(&OUTLOOK_CALENDAR_SCOPE));
        configure_outlook_grants(&mut client, &[OAuthPurpose::Calendar], None);
        assert_eq!(client.scopes.last(), Some(&OUTLOOK_CALENDAR_SCOPE));
        assert!(client
            .scopes
            .contains(&"https://graph.microsoft.com/Mail.ReadWrite"));

        // A mail reconnect keeps a calendar the same client was granted.
        let granted = load_stored_oauth(
            &serde_json::json!({"oauth": {
                "client_id": "desktop",
                "scope": "openid Mail.ReadWrite Calendars.ReadWrite"
            }})
            .to_string(),
        )
        .unwrap();
        configure_outlook_grants(&mut client, &[OAuthPurpose::Mail], Some(&granted));
        assert!(client.scopes.contains(&OUTLOOK_CALENDAR_SCOPE));
        client.client_id = "replacement".into();
        configure_outlook_grants(&mut client, &[OAuthPurpose::Mail], Some(&granted));
        assert!(!client.scopes.contains(&OUTLOOK_CALENDAR_SCOPE));
    }

    #[test]
    fn outlook_grants_match_prefixed_and_bare_scope_names() {
        let config = |scope: Option<&str>| {
            serde_json::json!({"oauth": {"provider": "outlook", "scope": scope}}).to_string()
        };
        assert!(outlook_scope_granted(
            &config(Some(
                "openid https://graph.microsoft.com/calendars.readwrite"
            )),
            OUTLOOK_CALENDAR_SCOPE
        ));
        assert!(outlook_scope_granted(
            &config(Some("Mail.ReadWrite Calendars.ReadWrite")),
            OUTLOOK_CALENDAR_SCOPE
        ));
        assert!(!outlook_scope_granted(
            &config(Some("Mail.ReadWrite Calendars.Read")),
            OUTLOOK_CALENDAR_SCOPE
        ));
        // Accounts from before the calendar existed recorded no grant for it.
        assert!(!outlook_scope_granted(
            &config(None),
            OUTLOOK_CALENDAR_SCOPE
        ));
    }

    #[test]
    fn an_outlook_calendar_connection_must_return_calendar_access() {
        let calendar = OAuthGrantRequest {
            purpose: OAuthPurpose::Calendar,
            optional: Vec::new(),
            scopes: vec![
                "Mail.ReadWrite".into(),
                "Mail.Send".into(),
                OUTLOOK_CALENDAR_SCOPE.into(),
            ],
        };
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: None,
            token_type: None,
            scope: Some("Mail.ReadWrite Mail.Send".into()),
            expires_at: None,
        };
        assert_eq!(
            validate_outlook_grant(&mut token, &calendar),
            Err("backend.errors.oauthCalendarPermissionRequired")
        );
        token.scope = Some("Mail.ReadWrite Calendars.ReadWrite".into());
        assert_eq!(
            validate_outlook_grant(&mut token, &calendar),
            Err("backend.errors.oauthMailPermissionRequired")
        );
        token.scope = Some("Mail.ReadWrite Mail.Send Calendars.ReadWrite".into());
        assert_eq!(validate_outlook_grant(&mut token, &calendar), Ok(()));
        // A plain sign-in keeps whatever Microsoft returned.
        let mail = OAuthGrantRequest {
            purpose: OAuthPurpose::Mail,
            ..calendar
        };
        token.scope = Some("Mail.ReadWrite".into());
        assert_eq!(validate_outlook_grant(&mut token, &mail), Ok(()));
    }

    fn consent_over_a_longer_grant(
        provider: OAuthProvider,
        requested: &[&str],
        returned: Option<&str>,
    ) -> Option<String> {
        let request = OAuthGrantRequest {
            purpose: OAuthPurpose::Mail,
            optional: vec![OAuthPurpose::Rules],
            scopes: requested.iter().map(|scope| scope.to_string()).collect(),
        };
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: Some("refresh".into()),
            token_type: None,
            scope: returned.map(str::to_owned),
            expires_at: None,
        };
        match provider {
            OAuthProvider::Gmail => validate_google_grant(&mut token, &request).unwrap(),
            OAuthProvider::Outlook => validate_outlook_grant(&mut token, &request).unwrap(),
        }
        let previous = serde_json::json!({"oauth": {
            "client_id": "desktop", "refresh_token": "old", "scope": "previous-only"
        }})
        .to_string();
        let client = provider.build_config("desktop".into(), None, loopback_redirect_uri(1));
        let merged = merge_authorized_token_into_config(&previous, &client, &token).unwrap();
        load_stored_oauth(&merged).unwrap().scope
    }

    #[test]
    fn an_omitted_scope_records_what_was_requested() {
        for (provider, requested) in [
            (
                OAuthProvider::Gmail,
                [GOOGLE_MAIL_SCOPE, GOOGLE_SETTINGS_SCOPE].as_slice(),
            ),
            (
                OAuthProvider::Outlook,
                ["Mail.ReadWrite", "Mail.Send", OUTLOOK_RULES_SCOPE].as_slice(),
            ),
        ] {
            assert_eq!(
                consent_over_a_longer_grant(provider, requested, None),
                Some(requested.join(" "))
            );
        }
    }

    #[test]
    fn a_shorter_scope_is_recorded_as_given() {
        for (provider, requested, returned) in [
            (
                OAuthProvider::Gmail,
                [GOOGLE_MAIL_SCOPE, GOOGLE_SETTINGS_SCOPE].as_slice(),
                GOOGLE_MAIL_SCOPE,
            ),
            (
                OAuthProvider::Outlook,
                ["Mail.ReadWrite", "Mail.Send", OUTLOOK_RULES_SCOPE].as_slice(),
                "Mail.ReadWrite Mail.Send",
            ),
        ] {
            assert_eq!(
                consent_over_a_longer_grant(provider, requested, Some(returned)),
                Some(returned.into())
            );
        }
    }

    #[test]
    fn refresh_keeps_recorded_grants_but_replacement_clients_do_not_inherit_them() {
        let original = serde_json::json!({"oauth": { "client_id": "desktop",
            "refresh_token": "refresh", "scope": GOOGLE_MAIL_SCOPE }})
        .to_string();
        let mut client =
            OAuthProvider::Gmail.build_config("desktop".into(), None, loopback_redirect_uri(1));
        let token = OAuthTokenPayload {
            access_token: "fresh".into(),
            refresh_token: None,
            token_type: None,
            scope: None,
            expires_at: None,
        };
        let merged = merge_authorized_token_into_config(&original, &client, &token).unwrap();
        assert_eq!(google_scope_granted(&merged, GOOGLE_MAIL_SCOPE), Some(true));
        assert_eq!(
            google_scope_granted(&merged, GOOGLE_CALENDAR_SCOPE),
            Some(false)
        );
        client.client_id = "replacement".into();
        let merged = merge_authorized_token_into_config(&original, &client, &token).unwrap();
        assert_eq!(google_scope_granted(&merged, GOOGLE_MAIL_SCOPE), None);
    }

    #[tokio::test]
    async fn google_desktop_credential_reaches_code_exchange_and_token_refresh() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for grant in ["authorization_code", "refresh_token"] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut stream = tokio::io::BufReader::new(socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(stream.read_line(&mut headers).await.unwrap() > 0);
                }
                let length = headers
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                let form: std::collections::HashMap<_, _> = reqwest::Url::parse(&format!(
                    "http://localhost/?{}",
                    String::from_utf8(body).unwrap()
                ))
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
                assert_eq!(form["client_id"], "desktop-client");
                assert_eq!(form["client_secret"], "desktop-fixture");
                assert_eq!(form["grant_type"], grant);
                if grant == "authorization_code" {
                    assert_eq!(form["code_verifier"], "fixture-verifier");
                } else {
                    assert_eq!(form["refresh_token"], "retained-refresh");
                }
                let body =
                    r#"{"access_token":"fresh-access","token_type":"Bearer","expires_in":3600}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let mut config = OAuthProvider::Gmail.build_config(
            "desktop-client".into(),
            Some("desktop-fixture".into()),
            loopback_redirect_uri(49152),
        );
        config.token_url = format!("http://{address}");
        let token = exchange_code_for_token(&config, "fixture-code", "fixture-verifier")
            .await
            .unwrap();
        assert_eq!(token.access_token, "fresh-access");
        let token = refresh_access_token(&config, "retained-refresh")
            .await
            .unwrap();
        assert_eq!(token.refresh_token.as_deref(), Some("retained-refresh"));
        server.await.unwrap();
    }

    #[test]
    fn stored_oauth_config_supplies_client_details_without_process_env() {
        let stored = StoredOAuthConfig {
            provider: Some("gmail".to_string()),
            client_id: Some("stored-client-id".to_string()),
            client_secret: Some("stored-secret".to_string()),
            redirect_uri: Some("http://127.0.0.1:8765/oauth/callback".to_string()),
            access_token: Some("access".to_string()),
            refresh_token: Some("refresh".to_string()),
            token_type: None,
            scope: None,
            expires_at: Some("2000-01-01T00:00:00Z".to_string()),
            connected_at: None,
        };

        let config = OAuthProvider::Gmail
            .load_config_for_stored(&stored)
            .expect("stored oauth config should be enough for refresh");

        assert_eq!(config.client_id, "stored-client-id");
        assert_eq!(config.client_secret.as_deref(), Some("stored-secret"));
        assert_eq!(config.redirect_uri, "http://127.0.0.1:8765/oauth/callback");
        assert_eq!(config.token_url, "https://oauth2.googleapis.com/token");
    }

    /// Confidential web-client secrets must never be distributed. Google's
    /// installed desktop credential uses a separate, explicit build input.
    #[test]
    fn confidential_client_secrets_are_not_baked_into_the_binary() {
        let build_rs = include_str!("../../build.rs");
        let baked_keys = build_rs
            .split_once("const BAKED_KEYS")
            .expect("build.rs declares BAKED_KEYS")
            .1
            .split_once("];")
            .expect("the list is terminated")
            .0;

        for key in [
            "SATCHEL_GMAIL_CLIENT_SECRET",
            "SATCHEL_OUTLOOK_CLIENT_SECRET",
        ] {
            assert!(
                !baked_keys.contains(&format!("\"{key}\"")),
                "{key} must not be compiled into the binary"
            );
            assert!(
                compiled_env(key).is_none(),
                "{key} still resolves from the compiled environment"
            );
        }
    }

    /// The secret must not ride along into backups and platform exports.
    #[test]
    fn reconnect_does_not_transfer_a_refresh_token_between_client_ids() {
        let original = serde_json::json!({
            "custom_setting": "keep",
            "oauth": {
                "client_id": "old-client",
                "refresh_token": "old-client-refresh",
                "client_secret": "old-confidential-secret"
            }
        });
        let client = OAuthProvider::Gmail.build_config(
            "desktop-client".into(),
            Some("public-desktop-credential".into()),
            loopback_redirect_uri(49152),
        );
        let token = OAuthTokenPayload {
            access_token: "new-access".into(),
            refresh_token: None,
            token_type: Some("Bearer".into()),
            scope: None,
            expires_at: None,
        };
        let merged =
            merge_authorized_token_into_config(&original.to_string(), &client, &token).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["oauth"]["client_id"], "desktop-client");
        assert!(value["oauth"]["refresh_token"].is_null());
        assert!(value["oauth"].get("client_secret").is_none());
        assert_eq!(value["custom_setting"], "keep");
    }

    #[test]
    fn merge_token_into_config_omits_the_client_secret() {
        let stored = serde_json::json!({
            "oauth": {
                "provider": "gmail",
                "client_id": "stored-client-id",
                "client_secret": "stored-secret",
                "redirect_uri": "http://127.0.0.1:8765/oauth/callback",
                "refresh_token": "refresh",
            }
        })
        .to_string();
        let token = OAuthTokenPayload {
            access_token: "fresh-access".into(),
            refresh_token: None,
            token_type: Some("Bearer".into()),
            scope: None,
            expires_at: None,
        };

        let merged = merge_token_into_config(&stored, OAuthProvider::Gmail, &token)
            .expect("merging a refreshed token");
        let value: Value = serde_json::from_str(&merged).expect("merged config is json");

        assert_eq!(value["oauth"]["client_id"], "stored-client-id");
        assert_eq!(value["oauth"]["access_token"], "fresh-access");
        assert!(
            value["oauth"].get("client_secret").is_none(),
            "the account row still carries a client secret: {merged}"
        );
    }

    /// The build script bakes a list of keys; `compiled_env` maps them back.
    ///
    /// Two lists that must agree, in two files, with no compiler check between
    /// them: adding a key to the build script and forgetting the match arm
    /// leaves the value compiled into the binary and unreachable — which on a
    /// phone looks exactly like the "missing SATCHEL_GMAIL_CLIENT_ID" this
    /// whole mechanism exists to prevent.
    #[test]
    fn every_baked_key_can_be_read_back() {
        let build_rs = include_str!("../../build.rs");
        let list = build_rs
            .split_once("const BAKED_KEYS")
            .expect("build.rs declares BAKED_KEYS")
            .1
            .split_once("];")
            .expect("the list is terminated")
            .0;

        let keys: Vec<&str> = list
            .split('"')
            .filter(|part| part.starts_with("SATCHEL_"))
            .collect();
        assert!(!keys.is_empty(), "expected the build script to bake keys");

        // Matches on the source, not on the runtime answer: a machine without a
        // `.env` bakes nothing, and the arm still has to be there.
        for key in keys {
            assert!(
                include_str!("oauth.rs").contains(&format!("\"{key}\" => option_env!")),
                "{key} is baked but compiled_env has no arm for it"
            );
        }
    }

    #[test]
    fn mobile_build_carries_explicit_oauth_redirect_uris() {
        let build_rs = include_str!("../../build.rs");
        let baked_keys = build_rs
            .split_once("const BAKED_KEYS")
            .expect("build.rs declares BAKED_KEYS")
            .1
            .split_once("];")
            .expect("the list is terminated")
            .0;

        for key in ["SATCHEL_GMAIL_REDIRECT_URI", "SATCHEL_OUTLOOK_REDIRECT_URI"] {
            assert!(
                baked_keys.contains(&format!("\"{key}\"")),
                "{key} must be available to mobile OAuth flows"
            );
        }
    }

    /// A pinned port must survive, because the person who pinned it registered
    /// exactly that address with their provider.
    #[test]
    fn a_pinned_loopback_port_is_recognised() {
        assert_eq!(
            super::pinned_loopback_port("http://127.0.0.1:8765/oauth/callback"),
            Some(8765)
        );
        assert_eq!(
            super::pinned_loopback_port("http://localhost:1234/oauth/callback"),
            Some(1234)
        );
    }

    /// Anything that is not a loopback address pins nothing, and the flow is
    /// then free to take whatever port the operating system offers.
    #[test]
    fn only_loopback_addresses_pin_a_port() {
        for uri in [
            "https://example.com:8765/oauth/callback",
            "de.tbuck.satchel://oauth/callback",
            "http://192.168.1.5:8765/oauth/callback",
            "not a url",
        ] {
            assert_eq!(super::pinned_loopback_port(uri), None, "{uri}");
        }
        // No port at all means nothing to pin.
        assert_eq!(
            super::pinned_loopback_port("http://127.0.0.1/oauth/callback"),
            None
        );
    }

    /// The three-way choice the flow makes before it builds the authorization
    /// URL. Both platform arms are checked from one test binary, because the
    /// desktop test run is the only run there is.
    #[test]
    fn the_redirect_uri_follows_the_platform_unless_one_is_configured() {
        assert_eq!(
            super::redirect_uri_for(OAuthPlatform::Desktop, None, 49152),
            "http://127.0.0.1:49152/oauth/callback"
        );
        assert_eq!(
            super::redirect_uri_for(OAuthPlatform::Mobile, None, 49152),
            "de.tbuck.satchel://oauth/callback"
        );
        for platform in [OAuthPlatform::Desktop, OAuthPlatform::Mobile] {
            assert_eq!(
                super::redirect_uri_for(platform, Some(" https://satchel.test/cb "), 49152),
                "https://satchel.test/cb",
                "{platform:?}"
            );
            // An empty environment variable configures nothing.
            assert_eq!(
                super::redirect_uri_for(platform, Some("  "), 49152),
                super::redirect_uri_for(platform, None, 49152),
                "{platform:?}"
            );
        }
    }

    /// The path has to stay put: the callback listener matches on it, and the
    /// provider compares the whole string when the code is exchanged.
    #[test]
    fn the_loopback_uri_keeps_its_callback_path() {
        assert_eq!(
            super::loopback_redirect_uri(49152),
            "http://127.0.0.1:49152/oauth/callback"
        );
    }
    #[test]
    fn calendar_write_is_requested_on_top_of_the_read_grant_and_kept_afterwards() {
        let mut client =
            OAuthProvider::Gmail.build_config("desktop".into(), None, loopback_redirect_uri(1));
        configure_google_grants(&mut client, &[OAuthPurpose::CalendarWrite], None);
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CALENDAR_SCOPE,
                GOOGLE_CALENDAR_WRITE_SCOPE
            ]
        );
        // A later mail or contacts reconnect repeats the write grant.
        let stored = load_stored_oauth(&serde_json::json!({"oauth": {
            "client_id": "desktop",
            "scope": format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_SCOPE} {GOOGLE_CALENDAR_WRITE_SCOPE}")
        }}).to_string()).unwrap();
        configure_google_grants(&mut client, &[OAuthPurpose::Contacts], Some(&stored));
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CONTACTS_SCOPE,
                GOOGLE_CALENDAR_SCOPE,
                GOOGLE_CALENDAR_WRITE_SCOPE
            ]
        );
        // The read grant alone never asks for write access.
        let read_only = load_stored_oauth(&serde_json::json!({"oauth": {
            "client_id": "desktop", "scope": format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_SCOPE}")
        }}).to_string()).unwrap();
        configure_google_grants(&mut client, &[OAuthPurpose::Calendar], Some(&read_only));
        assert_eq!(client.scopes, [GOOGLE_MAIL_SCOPE, GOOGLE_CALENDAR_SCOPE]);
    }

    #[test]
    fn a_calendar_write_consent_without_the_write_scope_is_refused() {
        let request = OAuthGrantRequest {
            purpose: OAuthPurpose::CalendarWrite,
            optional: Vec::new(),
            scopes: vec![
                GOOGLE_MAIL_SCOPE.into(),
                GOOGLE_CALENDAR_SCOPE.into(),
                GOOGLE_CALENDAR_WRITE_SCOPE.into(),
            ],
        };
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: None,
            token_type: None,
            scope: Some(format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_SCOPE}")),
            expires_at: None,
        };
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthCalendarPermissionRequired")
        );
        // The events scope alone leaves the mirror unable to read the calendar.
        token.scope = Some(format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_WRITE_SCOPE}"));
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthCalendarPermissionRequired")
        );
        token.scope = Some(format!(
            "{GOOGLE_MAIL_SCOPE} {GOOGLE_CALENDAR_SCOPE} {GOOGLE_CALENDAR_WRITE_SCOPE}"
        ));
        assert_eq!(validate_google_grant(&mut token, &request), Ok(()));
        assert_eq!(
            OAuthPurpose::parse(Some("calendar_write")),
            Ok(OAuthPurpose::CalendarWrite)
        );
    }

    #[test]
    fn contacts_write_is_requested_on_top_of_the_read_grant_and_kept_afterwards() {
        let mut client =
            OAuthProvider::Gmail.build_config("desktop".into(), None, loopback_redirect_uri(1));
        configure_google_grants(&mut client, &[OAuthPurpose::ContactsWrite], None);
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CONTACTS_SCOPE,
                GOOGLE_CONTACTS_WRITE_SCOPE
            ]
        );
        let stored = load_stored_oauth(&serde_json::json!({"oauth": {
            "client_id": "desktop",
            "scope": format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CONTACTS_SCOPE} {GOOGLE_CONTACTS_WRITE_SCOPE}")
        }}).to_string()).unwrap();
        configure_google_grants(&mut client, &[OAuthPurpose::Mail], Some(&stored));
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CONTACTS_SCOPE,
                GOOGLE_CONTACTS_WRITE_SCOPE
            ]
        );
        // The read grant alone never asks for write access.
        let read_only = load_stored_oauth(&serde_json::json!({"oauth": {
            "client_id": "desktop", "scope": format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CONTACTS_SCOPE}")
        }}).to_string()).unwrap();
        configure_google_grants(&mut client, &[OAuthPurpose::Contacts], Some(&read_only));
        assert_eq!(client.scopes, [GOOGLE_MAIL_SCOPE, GOOGLE_CONTACTS_SCOPE]);
    }

    #[test]
    fn outlook_contacts_write_is_added_only_on_request_or_when_granted() {
        let mut client =
            OAuthProvider::Outlook.build_config("desktop".into(), None, loopback_redirect_uri(1));
        configure_outlook_grants(&mut client, &[OAuthPurpose::Mail], None);
        assert!(!client.scopes.contains(&OUTLOOK_CONTACTS_WRITE_SCOPE));
        configure_outlook_grants(&mut client, &[OAuthPurpose::ContactsWrite], None);
        assert!(client.scopes.contains(&OUTLOOK_CONTACTS_WRITE_SCOPE));
        let stored = load_stored_oauth(
            &serde_json::json!({"oauth": {
                "client_id": "desktop", "scope": "Mail.ReadWrite contacts.readwrite"
            }})
            .to_string(),
        )
        .unwrap();
        configure_outlook_grants(&mut client, &[OAuthPurpose::Mail], Some(&stored));
        assert!(client.scopes.contains(&OUTLOOK_CONTACTS_WRITE_SCOPE));
    }

    #[test]
    fn a_contacts_write_consent_without_the_write_scope_is_refused() {
        let request = OAuthGrantRequest {
            purpose: OAuthPurpose::ContactsWrite,
            optional: Vec::new(),
            scopes: vec![GOOGLE_MAIL_SCOPE.into(), GOOGLE_CONTACTS_WRITE_SCOPE.into()],
        };
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: None,
            token_type: None,
            scope: Some(format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CONTACTS_SCOPE}")),
            expires_at: None,
        };
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthContactsWritePermissionRequired")
        );
        token.scope = Some(format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_CONTACTS_WRITE_SCOPE}"));
        assert_eq!(validate_google_grant(&mut token, &request), Ok(()));
        let mut outlook = OAuthTokenPayload {
            scope: Some("Mail.ReadWrite Mail.Send Contacts.Read".into()),
            ..token.clone()
        };
        assert_eq!(
            validate_outlook_grant(&mut outlook, &request),
            Err("backend.errors.oauthContactsWritePermissionRequired")
        );
        assert_eq!(
            OAuthPurpose::parse(Some("contacts_write")),
            Ok(OAuthPurpose::ContactsWrite)
        );
    }

    #[test]
    fn one_google_consent_asks_for_every_chosen_purpose_once() {
        let mut client =
            OAuthProvider::Gmail.build_config("desktop".into(), None, loopback_redirect_uri(1));
        let stored = load_stored_oauth(
            &serde_json::json!({"oauth": {
                "client_id": "desktop",
                "scope": format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_OTHER_CONTACTS_SCOPE}")
            }})
            .to_string(),
        )
        .unwrap();
        configure_google_grants(
            &mut client,
            &[
                OAuthPurpose::Calendar,
                OAuthPurpose::CalendarWrite,
                OAuthPurpose::Rules,
            ],
            Some(&stored),
        );
        assert_eq!(
            client.scopes,
            [
                GOOGLE_MAIL_SCOPE,
                GOOGLE_CALENDAR_SCOPE,
                GOOGLE_CALENDAR_WRITE_SCOPE,
                GOOGLE_SETTINGS_SCOPE,
                GOOGLE_OTHER_CONTACTS_SCOPE
            ]
        );
    }

    #[test]
    fn one_outlook_consent_asks_for_the_union_of_the_chosen_scopes() {
        let mut client =
            OAuthProvider::Outlook.build_config("desktop".into(), None, loopback_redirect_uri(1));
        configure_outlook_grants(
            &mut client,
            &[
                OAuthPurpose::Calendar,
                OAuthPurpose::CalendarWrite,
                OAuthPurpose::ContactsWrite,
                OAuthPurpose::Rules,
            ],
            None,
        );
        let mut expected = OUTLOOK_BASE_SCOPES.to_vec();
        expected.extend([
            OUTLOOK_CONTACTS_WRITE_SCOPE,
            OUTLOOK_CALENDAR_SCOPE,
            OUTLOOK_RULES_SCOPE,
        ]);
        assert_eq!(client.scopes, expected);
        // The base sign-in reads contacts already.
        assert!(!OAuthPurpose::Contacts.needs_consent(OAuthProvider::Outlook));
        assert!(OAuthPurpose::Contacts.needs_consent(OAuthProvider::Gmail));
    }

    #[test]
    fn a_partly_granted_set_is_kept_and_only_mail_is_required() {
        let request = OAuthGrantRequest {
            purpose: OAuthPurpose::Mail,
            optional: vec![OAuthPurpose::CalendarWrite, OAuthPurpose::Rules],
            scopes: vec![GOOGLE_MAIL_SCOPE.into()],
        };
        assert!(request.adds_access());
        let granted = format!("{GOOGLE_MAIL_SCOPE} {GOOGLE_SETTINGS_SCOPE}");
        let mut token = OAuthTokenPayload {
            access_token: "access".into(),
            refresh_token: None,
            token_type: None,
            scope: Some(granted.clone()),
            expires_at: None,
        };
        assert_eq!(validate_google_grant(&mut token, &request), Ok(()));
        // The stored scope is what was granted, not what was asked for.
        assert_eq!(token.scope, Some(granted));
        token.scope = Some("Mail.ReadWrite Mail.Send MailboxSettings.ReadWrite".into());
        assert_eq!(validate_outlook_grant(&mut token, &request), Ok(()));
        for incomplete in ["Mail.ReadWrite", "Mail.Send"] {
            token.scope = Some(format!("{incomplete} MailboxSettings.ReadWrite"));
            assert_eq!(
                validate_outlook_grant(&mut token, &request),
                Err("backend.errors.oauthMailPermissionRequired")
            );
        }
        token.scope = Some(GOOGLE_SETTINGS_SCOPE.into());
        assert_eq!(
            validate_google_grant(&mut token, &request),
            Err("backend.errors.oauthMailPermissionRequired")
        );
    }

    #[test]
    fn a_flow_started_before_purpose_sets_still_reads_its_request() {
        let request: OAuthGrantRequest =
            serde_json::from_str(r#"{"purpose":"calendar_write","scopes":["a"]}"#).unwrap();
        assert_eq!(request.purpose, OAuthPurpose::CalendarWrite);
        assert!(request.optional.is_empty());
        for grant in OPTIONAL_GRANTS {
            // The table, the wire name and `parse` agree.
            assert_eq!(OAuthPurpose::parse(Some(grant.name)), Ok(grant.purpose));
            assert_eq!(
                serde_json::to_value(grant.purpose).unwrap(),
                serde_json::Value::String(grant.purpose.name().into())
            );
        }
    }
}
