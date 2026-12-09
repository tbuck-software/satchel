//! Tauri-free persistence for mail account lifecycle operations.

use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};
use thiserror::Error;

use crate::{
    accounts::{decrypt_account_config, encrypt_account_config, AccountConfig, ProviderConfig},
    providers::{imap::ImapProvider, pop3::Pop3Provider, security::MailSecurity},
    utils::oauth::{self, OAuthIdentity, OAuthProvider, OAuthTokenPayload},
};

const DEFAULT_COLOR: &str = "#55a6ff";
/// The swatches a new account takes its colour from, first unused first.
/// `src/config/accountColors.ts` holds the same list for the picker.
pub const ACCOUNT_COLORS: [&str; 8] = [
    DEFAULT_COLOR,
    "#4cd68a",
    "#f0b232",
    "#a97fff",
    "#3ad4e5",
    "#f06898",
    "#ff9f43",
    "#ff5a5a",
];
/// A 128px picture is a few kilobytes as WebP or JPEG; this leaves room for
/// a PNG without letting a photo straight off the camera into every list.
pub const MAX_AVATAR_BYTES: usize = 96 * 1024;
/// Characters, not bytes. Longer names only get cut off in every list.
pub const MAX_ACCOUNT_NAME_CHARS: usize = 120;
const CREDENTIALS_REF: &str = "encrypted-in-config";
const IMAP_PROVIDER: &str = "imap";
const POP3_PROVIDER: &str = "pop3";

#[derive(Clone)]
pub struct CreateEmailAccount {
    pub display_name: String,
    /// Satchel's own name for the account; `None` shows the sender name.
    pub label: Option<String>,
    pub email: String,
    pub provider: String,
    /// Plain JSON. The repository encrypts it before the database write.
    pub config: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct AccountSummary {
    pub id: String,
    /// The name on outgoing mail.
    pub display_name: String,
    /// The account's name in Satchel's lists; `None` shows `display_name`.
    pub label: Option<String>,
    pub email: String,
    pub provider: String,
    pub kind: String,
    pub color: Option<String>,
    pub last_oauth_error: Option<String>,
    pub last_oauth_error_at: Option<String>,
    pub last_sync_at: Option<String>,
    pub sync_status: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_sync_error_at: Option<String>,
    pub sync_progress_json: Option<String>,
    pub avatar: Option<String>,
    /// Space-separated, as the provider reported them; `None` until a sign-in or refresh.
    pub oauth_granted_scopes: Option<String>,
    /// Space-separated purposes whose hint was dismissed.
    pub permission_hint_dismissed: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImapAccountConnection {
    pub id: String,
    pub email: String,
    /// Decrypted JSON. The stored representation never leaves this repository.
    pub config: AccountConfig,
}

/// A password account's config with a new password in place, checked against
/// the server before [`AccountRepository::store_password_change`] keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordChange {
    pub account_id: String,
    pub email: String,
    pub provider: String,
    /// Decrypted JSON. The stored representation never leaves this repository.
    pub config: AccountConfig,
}

/// The connection security an IMAP or POP3 account states, `None` where it
/// leaves the choice to the port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionSecurity {
    pub incoming: Option<MailSecurity>,
    pub smtp: Option<MailSecurity>,
}

/// Which servers of an account are still stored with `tls: false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccountPlaintext {
    pub incoming: bool,
    pub smtp: bool,
}

/// A password account's config with new connection security in place, checked
/// against the server before [`AccountRepository::store_security_change`]
/// keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityChange {
    pub account_id: String,
    pub email: String,
    pub provider: String,
    pub security: ConnectionSecurity,
    /// Decrypted JSON. The stored representation never leaves this repository.
    pub config: AccountConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountProviderConfig {
    pub provider: String,
    /// Decrypted JSON. The stored representation never leaves this repository.
    pub config: AccountConfig,
}

/// Metadata and a decrypted configuration for active OAuth accounts.
pub struct ActiveAccountProviderConfig {
    pub id: String,
    pub provider: String,
    /// Decrypted JSON. The stored representation never leaves this repository.
    pub config: AccountConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthAccountStatus {
    pub account_id: String,
    pub provider: String,
    pub connected: bool,
    pub has_refresh_token: bool,
    pub expires_at: Option<String>,
    pub granted_scopes: Option<Vec<String>>,
    /// When the stored credentials were established, if the account has been
    /// connected since that field was introduced.
    pub connected_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OAuthAccountConnection {
    pub account_id: String,
    pub provider: String,
    pub has_refresh_token: bool,
    pub expires_at: Option<String>,
    pub granted_scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountIdentity {
    pub email: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarAccountConnection {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    /// Decrypted provider configuration.
    pub config: AccountConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CalendarAccountRef {
    pub id: String,
    pub email: String,
}

#[derive(Debug, FromRow)]
struct StoredAccountConnection {
    id: String,
    email: String,
    provider: String,
    config: String,
}

#[derive(Debug, FromRow)]
struct StoredProviderConfig {
    provider: String,
    config: String,
}

#[derive(Debug, FromRow)]
struct StoredActiveProviderConfig {
    id: String,
    provider: String,
    config: String,
}

#[derive(Debug, FromRow)]
struct StoredCalendarAccountConnection {
    id: String,
    email: String,
    display_name: Option<String>,
    config: String,
}

#[derive(Clone, FromRow)]
struct StoredOAuthAccount {
    id: String,
    display_name: String,
    email: String,
    provider: String,
    config: String,
}

#[derive(serde::Deserialize)]
struct OAuthConfigSnapshot {
    oauth: Option<StoredOAuthData>,
}

#[derive(serde::Deserialize)]
struct StoredOAuthData {
    provider: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<String>,
    connected_at: Option<String>,
    scope: Option<String>,
}

#[derive(Debug, Error)]
pub enum AccountError {
    #[error("account was not found")]
    NotFound,
    #[error("account does not use IMAP")]
    NotImap,
    #[error("account has no password to replace")]
    NoPassword,
    #[error("account configuration is invalid")]
    ConfigurationInvalid,
    #[error("account credentials could not be accessed")]
    CredentialAccess { detail: String },
    #[error("oauth provider did not return an email address")]
    OAuthIdentityMissing,
    #[error("oauth identity does not match the selected account")]
    OAuthIdentityMismatch,
    #[error("the provider returned no refresh token for this consent")]
    OAuthRefreshTokenMissing,
    #[error("a later authorization for this account replaced this one")]
    OAuthFlowSuperseded,
    #[error("an IMAP account cannot be replaced by OAuth")]
    OAuthImapConflict,
    #[error("oauth account configuration is invalid")]
    OAuthConfiguration { detail: String },
    #[error("account colour must be #rrggbb")]
    ColorInvalid,
    #[error("account picture must be a small PNG, JPEG or WebP data URL")]
    AvatarInvalid,
    #[error("account name is too long or holds control characters")]
    NameInvalid,
    #[error("account persistence failed")]
    Persistence(#[source] sqlx::Error),
    #[error("the pinned certificates could not be stored with the account")]
    PinsNotStored { detail: String },
}

impl From<sqlx::Error> for AccountError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(error)
    }
}

/// The certificates a setup confirmed, for the servers of the account it creates.
pub struct PinAdoption<'a> {
    pub setup_id: &'a str,
    pub endpoints: &'a [(crate::providers::tls_trust::MailProtocol, String, u16)],
}

/// Owns the durable account lifecycle and the credential-at-rest policy.
pub struct AccountRepository<'a> {
    pool: &'a SqlitePool,
}

impl<'a> AccountRepository<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    /// Merge DAV settings into the latest config under a writer reservation.
    /// Probing/discovery happens before this call; credentials and unrelated
    /// settings are never copied from the caller's earlier snapshot.
    pub async fn update_dav_config(
        &self,
        account_id: &str,
        caldav: Option<crate::providers::dav::DavConfig>,
        carddav: Option<crate::providers::dav::DavConfig>,
        remove_missing: bool,
    ) -> Result<AccountConfig, AccountError> {
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let stored: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = ? AND is_active = 1")
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AccountError::NotFound)?;
        let current = decrypt_account_config(account_id, &stored)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let mut value: serde_json::Value =
            serde_json::from_str(&current).map_err(|_| AccountError::ConfigurationInvalid)?;
        let object = value
            .as_object_mut()
            .ok_or(AccountError::ConfigurationInvalid)?;
        for (field, config) in [("caldav", caldav), ("carddav", carddav)] {
            if let Some(config) = config {
                object.insert(
                    field.into(),
                    serde_json::to_value(config).map_err(|_| AccountError::ConfigurationInvalid)?,
                );
            } else if remove_missing {
                object.remove(field);
            }
        }
        let serialized = value.to_string();
        let encrypted = encrypt_account_config(account_id, &serialized)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        sqlx::query("UPDATE accounts SET config = ?, updated_at = ? WHERE id = ?")
            .bind(encrypted)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(AccountConfig::from_plaintext(serialized))
    }

    /// Who files the Sent copy of a mail this IMAP account submits over SMTP.
    pub async fn sent_copy_mode(
        &self,
        account_id: &str,
    ) -> Result<crate::providers::imap::SentCopyMode, AccountError> {
        let stored: (String, String) =
            sqlx::query_as("SELECT provider, config FROM accounts WHERE id = ? AND is_active = 1")
                .bind(account_id)
                .fetch_optional(self.pool)
                .await?
                .ok_or(AccountError::NotFound)?;
        if stored.0 != IMAP_PROVIDER {
            return Err(AccountError::NotImap);
        }
        wait_for_credentials().await?;
        let config = decrypt_account_config(account_id, &stored.1)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let value: serde_json::Value =
            serde_json::from_str(&config).map_err(|_| AccountError::ConfigurationInvalid)?;
        Ok(["/smtp/sent_copy", "/imap/smtp/sent_copy"]
            .iter()
            .find_map(|pointer| value.pointer(pointer))
            .and_then(|mode| serde_json::from_value(mode.clone()).ok())
            .unwrap_or_default())
    }

    /// Store `smtp.sent_copy` in the latest config; `auto` removes it.
    pub async fn set_sent_copy_mode(
        &self,
        account_id: &str,
        mode: crate::providers::imap::SentCopyMode,
    ) -> Result<(), AccountError> {
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let stored: (String, String) =
            sqlx::query_as("SELECT provider, config FROM accounts WHERE id = ? AND is_active = 1")
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AccountError::NotFound)?;
        if stored.0 != IMAP_PROVIDER {
            return Err(AccountError::NotImap);
        }
        let current = decrypt_account_config(account_id, &stored.1)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let mut value: serde_json::Value =
            serde_json::from_str(&current).map_err(|_| AccountError::ConfigurationInvalid)?;
        let root = value
            .as_object_mut()
            .ok_or(AccountError::ConfigurationInvalid)?;
        // The inline copy would only be shadowed; drop it so there is one.
        if let Some(inline) = root
            .get_mut("imap")
            .and_then(|imap| imap.get_mut("smtp"))
            .and_then(serde_json::Value::as_object_mut)
        {
            inline.remove("sent_copy");
        }
        if mode == crate::providers::imap::SentCopyMode::Auto {
            if let Some(smtp) = root
                .get_mut("smtp")
                .and_then(serde_json::Value::as_object_mut)
            {
                smtp.remove("sent_copy");
            }
        } else {
            let smtp = root
                .entry("smtp")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
                .ok_or(AccountError::ConfigurationInvalid)?;
            smtp.insert(
                "sent_copy".into(),
                serde_json::to_value(mode).map_err(|_| AccountError::ConfigurationInvalid)?,
            );
        }
        let encrypted = encrypt_account_config(account_id, &value.to_string())
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        sqlx::query("UPDATE accounts SET config = ?, updated_at = ? WHERE id = ?")
            .bind(encrypted)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn exists(&self, account_id: &str) -> Result<bool, AccountError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(1) FROM accounts WHERE id = ?")
            .bind(account_id)
            .fetch_one(self.pool)
            .await?;
        Ok(count > 0)
    }

    pub async fn owns_primary_identity(
        &self,
        account_id: &str,
        identity_email: &str,
    ) -> Result<bool, AccountError> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(1) FROM accounts WHERE id = ? AND lower(trim(email)) = ?",
        )
        .bind(account_id)
        .bind(identity_email)
        .fetch_one(self.pool)
        .await?;
        Ok(count > 0)
    }

    pub async fn primary_email(&self, account_id: &str) -> Result<Option<String>, AccountError> {
        primary_email(self.pool, account_id)
            .await
            .map_err(Into::into)
    }

    pub async fn first_active_id(&self) -> Result<Option<String>, AccountError> {
        sqlx::query_scalar(
            "SELECT id FROM accounts WHERE is_active = 1 ORDER BY created_at ASC LIMIT 1",
        )
        .fetch_optional(self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn identity(&self, account_id: &str) -> Result<AccountIdentity, AccountError> {
        let row = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT email, display_name FROM accounts WHERE id = ? LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;
        Ok(AccountIdentity {
            email: row.0,
            display_name: row.1,
        })
    }

    pub async fn calendar_connection(
        &self,
        account_id: &str,
    ) -> Result<CalendarAccountConnection, AccountError> {
        let stored = sqlx::query_as::<_, StoredCalendarAccountConnection>(
            "SELECT id, email, display_name, config FROM accounts WHERE id = ? LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;
        wait_for_credentials().await?;
        let config = decrypt_account_config(&stored.id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        Ok(CalendarAccountConnection {
            id: stored.id,
            email: stored.email,
            display_name: stored.display_name,
            config,
        })
    }

    pub async fn list_active_gmail_calendar_accounts(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarAccountRef>, AccountError> {
        self.list_active_provider_accounts("gmail", account_id)
            .await
    }

    pub async fn list_active_outlook_calendar_accounts(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarAccountRef>, AccountError> {
        self.list_active_provider_accounts("outlook", account_id)
            .await
    }

    async fn list_active_provider_accounts(
        &self,
        provider: &str,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarAccountRef>, AccountError> {
        match account_id {
            Some(account_id) => sqlx::query_as::<_, CalendarAccountRef>(
                "SELECT id, email FROM accounts
                 WHERE id = ? AND provider = ? AND is_active = 1",
            )
            .bind(account_id)
            .bind(provider)
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
            None => sqlx::query_as::<_, CalendarAccountRef>(
                "SELECT id, email FROM accounts
                 WHERE provider = ? AND is_active = 1
                 ORDER BY created_at ASC",
            )
            .bind(provider)
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
        }
    }

    pub async fn list_active(&self) -> Result<Vec<AccountSummary>, AccountError> {
        sqlx::query_as::<_, AccountSummary>(
            "SELECT id, display_name, label, email, provider, kind, color,
                    last_oauth_error, last_oauth_error_at, last_sync_at,
                    sync_status, last_sync_error, last_sync_error_at,
                    sync_progress_json, avatar,
                    oauth_granted_scopes, permission_hint_dismissed
             FROM accounts
             WHERE is_active = 1
             ORDER BY created_at ASC",
        )
        .fetch_all(self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn create_email(
        &self,
        input: CreateEmailAccount,
    ) -> Result<AccountSummary, AccountError> {
        wait_for_credentials().await?;
        let mut connection = self.pool.acquire().await?;
        Self::insert_email(&mut connection, input).await
    }

    /// [`Self::create_email`], with the certificates confirmed during setup stored
    /// in the same transaction. If they cannot be stored nothing is written:
    /// not the new account, and not the reactivation of an existing one, whose
    /// mail stays untouched.
    pub async fn create_email_adopting_pins(
        &self,
        input: CreateEmailAccount,
        adoption: Option<PinAdoption<'_>>,
    ) -> Result<AccountSummary, AccountError> {
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let account = Self::insert_email(&mut tx, input).await?;
        let adopted = match adoption {
            Some(adoption) => Some(
                crate::providers::tls_trust::store_adopted_pins(
                    &mut tx,
                    adoption.setup_id,
                    &account.id,
                    adoption.endpoints,
                )
                .await
                .map_err(|error| AccountError::PinsNotStored {
                    detail: format!("{error:?}"),
                })?,
            ),
            None => None,
        };
        tx.commit().await?;
        if let Some(adopted) = adopted {
            adopted.publish();
        }
        Ok(account)
    }

    /// Import once, even if two setup windows claim the same mailbox.
    pub async fn import_email_accounts(
        &self,
        inputs: Vec<CreateEmailAccount>,
    ) -> Result<Vec<AccountSummary>, AccountError> {
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut created = Vec::new();
        for input in inputs {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE kind = 'email' AND lower(trim(email)) = lower(trim(?)))",
            )
            .bind(&input.email)
            .fetch_one(&mut *tx)
            .await?;
            if exists {
                continue;
            }
            let mut row = Self::insert_email(&mut tx, input).await?;
            if matches!(row.provider.as_str(), "gmail" | "outlook") {
                row.last_oauth_error = Some("backend.errors.transferSignIn".to_owned());
                row.last_oauth_error_at = sqlx::query_scalar("UPDATE accounts SET last_oauth_error = ?, last_oauth_error_at = updated_at WHERE id = ? RETURNING last_oauth_error_at")
                    .bind(&row.last_oauth_error)
                    .bind(&row.id)
                    .fetch_one(&mut *tx)
                    .await?;
            }
            created.push(row);
        }
        tx.commit().await?;
        Ok(created)
    }

    async fn insert_email(
        connection: &mut sqlx::SqliteConnection,
        input: CreateEmailAccount,
    ) -> Result<AccountSummary, AccountError> {
        let now = chrono::Utc::now().to_rfc3339();
        let config = input.config.unwrap_or_else(|| serde_json::json!({}));
        // Adding the mailbox again after a credentials reset takes the old
        // account over, so its mail stays attached. Only password setups: an
        // OAuth setup can be cancelled afterwards, which deactivates the account,
        // so it signs in on the existing account from the banner instead.
        let password_based = matches!(input.provider.as_str(), IMAP_PROVIDER | POP3_PROVIDER);
        let reset: Option<String> = if !password_based {
            None
        } else {
            sqlx::query_scalar(
                "SELECT id FROM accounts
             WHERE kind = 'email' AND provider = ? AND lower(trim(email)) = lower(trim(?))
               AND last_oauth_error = ?
             ORDER BY created_at LIMIT 1",
            )
            .bind(&input.provider)
            .bind(&input.email)
            .bind(crate::credentials_reset::CREDENTIALS_RESET_ERROR)
            .fetch_optional(&mut *connection)
            .await?
        };
        if let Some(id) = reset {
            let stored_config = encrypt_account_config(&id, &config.to_string())
                .map_err(|detail| AccountError::CredentialAccess { detail })?;
            return sqlx::query_as::<_, AccountSummary>(
                "UPDATE accounts SET config = ?, is_active = 1, updated_at = ?,
                     last_oauth_error = NULL, last_oauth_error_at = NULL
                 WHERE id = ?
                 RETURNING id, display_name, label, email, provider, kind, color,
                           last_oauth_error, last_oauth_error_at, last_sync_at,
                           sync_status, last_sync_error, last_sync_error_at,
                           sync_progress_json, avatar,
                           oauth_granted_scopes, permission_hint_dismissed",
            )
            .bind(stored_config)
            .bind(&now)
            .bind(id)
            .fetch_one(connection)
            .await
            .map_err(Into::into);
        }
        let id = format!("acc-{}", uuid::Uuid::new_v4());
        let stored_config = encrypt_account_config(&id, &config.to_string())
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let color = next_account_color(&mut *connection).await?;
        let label = input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let display_name = input.display_name.trim();
        if !label.is_none_or(valid_account_name) || !valid_account_name(display_name) {
            return Err(AccountError::NameInvalid);
        }

        sqlx::query_as::<_, AccountSummary>(
            "INSERT INTO accounts
                (id, display_name, label, email, provider, config, credentials_ref,
                 sync_state, color, is_active, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
             RETURNING id, display_name, label, email, provider, kind, color,
                       last_oauth_error, last_oauth_error_at, last_sync_at,
                       sync_status, last_sync_error, last_sync_error_at,
                       sync_progress_json, avatar,
                       oauth_granted_scopes, permission_hint_dismissed",
        )
        .bind(&id)
        .bind(display_name)
        .bind(label)
        .bind(&input.email)
        .bind(&input.provider)
        .bind(stored_config)
        // Vestigial schema column. Credentials live in the encrypted config.
        .bind(CREDENTIALS_REF)
        .bind("{}")
        .bind(color)
        .bind(&now)
        .bind(&now)
        .fetch_one(connection)
        .await
        .map_err(Into::into)
    }

    pub async fn clear_oauth_error(&self, account_id: &str) -> Result<(), AccountError> {
        sqlx::query(
            "UPDATE accounts
             SET last_oauth_error = NULL, last_oauth_error_at = NULL, updated_at = ?
             WHERE id = ?",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(account_id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Recolour an account. The value is `#rrggbb`, stored as given.
    pub async fn set_color(&self, account_id: &str, color: &str) -> Result<(), AccountError> {
        if !valid_account_color(color) {
            return Err(AccountError::ColorInvalid);
        }
        let color = color.to_ascii_lowercase();
        self.update_appearance(account_id, "color", Some(&color))
            .await
    }

    /// Remember that the permission hint for these purposes was turned down.
    pub async fn dismiss_permission_hint(
        &self,
        account_id: &str,
        purposes: &[oauth::OAuthPurpose],
    ) -> Result<(), AccountError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !add_dismissed_permissions(&mut transaction, account_id, purposes).await? {
            return Err(AccountError::NotFound);
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Set or clear the account's picture. The frontend scales it down to
    /// 128px before it gets here; this only refuses what is not an image or
    /// is too large to belong in every account list.
    pub async fn set_avatar(
        &self,
        account_id: &str,
        avatar: Option<&str>,
    ) -> Result<(), AccountError> {
        if avatar.is_some_and(|value| !valid_account_avatar(value)) {
            return Err(AccountError::AvatarInvalid);
        }
        self.update_appearance(account_id, "avatar", avatar).await
    }

    /// Rename the account and set the name on its outgoing mail. A blank
    /// `label` falls back to the sender name; a blank sender name sends the
    /// bare address.
    pub async fn set_names(
        &self,
        account_id: &str,
        label: Option<&str>,
        sender_name: &str,
    ) -> Result<(), AccountError> {
        let label = label.map(str::trim).filter(|value| !value.is_empty());
        let sender_name = sender_name.trim();
        if !label.is_none_or(valid_account_name) || !valid_account_name(sender_name) {
            return Err(AccountError::NameInvalid);
        }
        let result = sqlx::query(
            "UPDATE accounts SET label = ?, display_name = ?, updated_at = ? WHERE id = ?",
        )
        .bind(label)
        .bind(sender_name)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(account_id)
        .execute(self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(AccountError::NotFound);
        }
        Ok(())
    }

    async fn update_appearance(
        &self,
        account_id: &str,
        column: &'static str,
        value: Option<&str>,
    ) -> Result<(), AccountError> {
        let statement = format!("UPDATE accounts SET {column} = ?, updated_at = ? WHERE id = ?");
        let result = sqlx::query(&statement)
            .bind(value)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .execute(self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(AccountError::NotFound);
        }
        Ok(())
    }

    pub async fn deactivate(&self, account_id: &str) -> Result<(), AccountError> {
        let result = sqlx::query("UPDATE accounts SET is_active = 0, updated_at = ? WHERE id = ?")
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .execute(self.pool)
            .await?;

        if result.rows_affected() == 0 {
            return Err(AccountError::NotFound);
        }
        Ok(())
    }

    /// Delete an account and everything that belongs to it.
    ///
    /// `deactivate` only sets `is_active = 0`: the mail vanishes from the UI —
    /// every list filters on that flag — and stays in the file, in every future
    /// backup, together with the account's encrypted credentials. `VACUUM`
    /// frees nothing, because nothing was deleted.
    ///
    /// The four tables from migration 0001 have no `ON DELETE CASCADE`, so they
    /// go by hand and in order; everything added later declares one and follows
    /// the account row. `messages` is deleted before `folders` because
    /// `pending_folder_id` (0062) points there, and the FTS index and the
    /// search projection empty themselves through their `AFTER DELETE`
    /// triggers.
    pub async fn delete(&self, account_id: &str) -> Result<(), AccountError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM accounts WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
        if exists.is_none() {
            return Err(AccountError::NotFound);
        }

        sqlx::query(
            "DELETE FROM attachments
             WHERE message_id IN (SELECT id FROM messages WHERE account_id = ?)",
        )
        .bind(account_id)
        .execute(&mut *tx)
        .await?;

        for statement in [
            "DELETE FROM thread_tags
             WHERE thread_id IN (SELECT id FROM threads WHERE account_id = ?)",
            "DELETE FROM workflow_events
             WHERE thread_id IN (SELECT id FROM threads WHERE account_id = ?)",
            "DELETE FROM imap_flag_reads_owed WHERE account_id = ?",
            "DELETE FROM gmail_flag_rechecks WHERE account_id = ?",
            // Rebuild markers are keyed by the local folder id.
            "DELETE FROM app_settings WHERE key IN (
               SELECT 'imap_target_rebuild.' || id FROM folders WHERE account_id = ?)",
            "DELETE FROM messages WHERE account_id = ?",
            "DELETE FROM folders WHERE account_id = ?",
            "DELETE FROM threads WHERE account_id = ?",
            "DELETE FROM accounts WHERE id = ?",
        ] {
            sqlx::query(statement)
                .bind(account_id)
                .execute(&mut *tx)
                .await?;
        }

        // The auth-park mark of src-tauri's sync::auth_park.
        sqlx::query("DELETE FROM app_settings WHERE key = ?")
            .bind(format!("sync.auth_parked.{account_id}"))
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(())
    }

    pub async fn load_active_imap_connection(
        &self,
        account_id: &str,
    ) -> Result<ImapAccountConnection, AccountError> {
        let stored = sqlx::query_as::<_, StoredAccountConnection>(
            "SELECT id, email, provider, config
             FROM accounts
             WHERE id = ? AND is_active = 1
             LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;

        if stored.provider != IMAP_PROVIDER {
            return Err(AccountError::NotImap);
        }
        wait_for_credentials().await?;
        let config = decrypt_account_config(&stored.id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        Ok(ImapAccountConnection {
            id: stored.id,
            email: stored.email,
            config,
        })
    }

    /// The account's config with `password` in place of the stored one.
    /// Only IMAP and POP3 accounts have a password; OAuth ones reconnect.
    pub async fn prepare_password_change(
        &self,
        account_id: &str,
        password: &str,
    ) -> Result<PasswordChange, AccountError> {
        let stored = sqlx::query_as::<_, StoredAccountConnection>(
            "SELECT id, email, provider, config
             FROM accounts
             WHERE id = ? AND is_active = 1
             LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;

        if stored.provider != IMAP_PROVIDER && stored.provider != POP3_PROVIDER {
            return Err(AccountError::NoPassword);
        }
        wait_for_credentials().await?;
        let config = decrypt_account_config(&stored.id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let replaced = config_with_password(&stored.provider, &config, password)?;
        Ok(PasswordChange {
            account_id: stored.id,
            email: stored.email,
            provider: stored.provider,
            config: AccountConfig::from_plaintext(replaced).owned_by(config.pin_owner()),
        })
    }

    /// The connection security an account's config states, and where it still
    /// says `tls: false`.
    pub async fn connection_security(
        &self,
        account_id: &str,
    ) -> Result<(ConnectionSecurity, AccountPlaintext), AccountError> {
        let (provider, config) = self.mail_config(account_id).await?;
        let value: serde_json::Value =
            serde_json::from_str(&config).map_err(|_| AccountError::ConfigurationInvalid)?;
        Ok((
            stated_security(&provider, &value),
            stored_plaintext(&provider, &config),
        ))
    }

    /// The account's config with `security` in place of the stored choice.
    pub async fn prepare_security_change(
        &self,
        account_id: &str,
        security: ConnectionSecurity,
    ) -> Result<SecurityChange, AccountError> {
        let stored = sqlx::query_as::<_, StoredAccountConnection>(
            "SELECT id, email, provider, config FROM accounts
             WHERE id = ? AND is_active = 1 LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;
        if stored.provider != IMAP_PROVIDER && stored.provider != POP3_PROVIDER {
            return Err(AccountError::NoPassword);
        }
        wait_for_credentials().await?;
        let config = decrypt_account_config(&stored.id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let replaced = config_with_security(&stored.provider, &config, security)?;
        Ok(SecurityChange {
            account_id: stored.id,
            email: stored.email,
            provider: stored.provider,
            security,
            config: AccountConfig::from_plaintext(replaced).owned_by(config.pin_owner()),
        })
    }

    /// Write the checked choice into the latest config under a writer
    /// reservation: only the security keys change, so a password or groupware
    /// save that landed while the server was asked survives.
    pub async fn store_security_change(&self, change: &SecurityChange) -> Result<(), AccountError> {
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let stored: String = sqlx::query_scalar(
            "SELECT config FROM accounts WHERE id = ? AND provider = ? AND is_active = 1",
        )
        .bind(&change.account_id)
        .bind(&change.provider)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AccountError::NotFound)?;
        let current = decrypt_account_config(&change.account_id, &stored)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let replaced = config_with_security(&change.provider, &current, change.security)?;
        let encrypted = encrypt_account_config(&change.account_id, &replaced)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        sqlx::query("UPDATE accounts SET config = ?, updated_at = ? WHERE id = ?")
            .bind(encrypted)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&change.account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn mail_config(&self, account_id: &str) -> Result<(String, String), AccountError> {
        let stored = sqlx::query_as::<_, StoredAccountConnection>(
            "SELECT id, email, provider, config FROM accounts
             WHERE id = ? AND is_active = 1 LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(AccountError::NotFound)?;
        if stored.provider != IMAP_PROVIDER && stored.provider != POP3_PROVIDER {
            return Err(AccountError::NoPassword);
        }
        wait_for_credentials().await?;
        let config = decrypt_account_config(&stored.id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        Ok((stored.provider, config.as_str().to_string()))
    }

    /// Write the checked password into the latest config under a writer
    /// reservation. Only the password fields change: a groupware save that
    /// landed while the login was checked online must survive.
    pub async fn store_password_change(&self, change: &PasswordChange) -> Result<(), AccountError> {
        let password = incoming_password(&change.provider, &change.config)?;
        wait_for_credentials().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let stored: String = sqlx::query_scalar(
            "SELECT config FROM accounts WHERE id = ? AND provider = ? AND is_active = 1",
        )
        .bind(&change.account_id)
        .bind(&change.provider)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AccountError::NotFound)?;
        let current = decrypt_account_config(&change.account_id, &stored)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        let replaced = config_with_password(&change.provider, &current, &password)?;
        let encrypted = encrypt_account_config(&change.account_id, &replaced)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        sqlx::query("UPDATE accounts SET config = ?, updated_at = ? WHERE id = ?")
            .bind(encrypted)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&change.account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Load provider metadata and its decrypted configuration for an account.
    ///
    /// Unlike active-connection loading, this is intentionally not limited to
    /// active accounts: vacation settings historically attempted a remote
    /// update for any existing account. A missing account is represented as
    /// `None` so callers can preserve that no-op behavior.
    pub async fn load_provider_config(
        &self,
        account_id: &str,
    ) -> Result<Option<AccountProviderConfig>, AccountError> {
        let stored = sqlx::query_as::<_, StoredProviderConfig>(
            "SELECT provider, config FROM accounts WHERE id = ? LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?;

        let Some(stored) = stored else {
            return Ok(None);
        };
        wait_for_credentials().await?;
        let config = decrypt_account_config(account_id, &stored.config)
            .map_err(|detail| AccountError::CredentialAccess { detail })?;
        Ok(Some(AccountProviderConfig {
            provider: stored.provider,
            config,
        }))
    }

    /// List active Gmail and Outlook accounts without exposing encrypted
    /// storage. Decryption is fail-fast, matching other account accessors.
    pub async fn list_active_oauth_configs(
        &self,
    ) -> Result<Vec<ActiveAccountProviderConfig>, AccountError> {
        let stored = sqlx::query_as::<_, StoredActiveProviderConfig>(
            "SELECT id, provider, config
             FROM accounts
             WHERE is_active = 1 AND provider IN ('gmail', 'outlook')",
        )
        .fetch_all(self.pool)
        .await?;

        if !stored.is_empty() {
            wait_for_credentials().await?;
        }
        stored
            .into_iter()
            .map(|account| {
                let config = decrypt_account_config(&account.id, &account.config)
                    .map_err(|detail| AccountError::CredentialAccess { detail })?;
                Ok(ActiveAccountProviderConfig {
                    id: account.id,
                    provider: account.provider,
                    config,
                })
            })
            .collect()
    }

    pub async fn oauth_status(&self, account_id: &str) -> Result<OAuthAccountStatus, AccountError> {
        let stored = load_stored_oauth_account(self.pool, account_id)
            .await?
            .ok_or(AccountError::NotFound)?;
        wait_for_credentials().await?;
        let config = decrypt_oauth_account(stored)?;
        let snapshot = serde_json::from_str::<OAuthConfigSnapshot>(&config.config)
            .unwrap_or(OAuthConfigSnapshot { oauth: None });
        let provider = snapshot
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.provider.clone())
            .unwrap_or(config.provider);

        Ok(OAuthAccountStatus {
            account_id: config.id,
            provider,
            connected: snapshot.oauth.is_some(),
            has_refresh_token: snapshot
                .oauth
                .as_ref()
                .and_then(|oauth| oauth.refresh_token.as_deref())
                .is_some_and(|token| !token.trim().is_empty()),
            connected_at: snapshot
                .oauth
                .as_ref()
                .and_then(|oauth| oauth.connected_at.clone()),
            granted_scopes: oauth::granted_scopes(
                snapshot
                    .oauth
                    .as_ref()
                    .and_then(|oauth| oauth.scope.as_deref()),
            ),
            expires_at: snapshot.oauth.and_then(|oauth| oauth.expires_at),
        })
    }

    /// Attach an OAuth identity to the selected placeholder or an existing
    /// provider account. Every config read is decrypted and every config write
    /// is encrypted; account mutation and placeholder retirement commit as one
    /// transaction.
    pub async fn connect_oauth(
        &self,
        session_account_id: &str,
        client: &oauth::OAuthClientConfig,
        token: &OAuthTokenPayload,
        identity: &OAuthIdentity,
        now: &str,
    ) -> Result<OAuthAccountConnection, AccountError> {
        self.connect_oauth_inner(
            session_account_id,
            client,
            token,
            identity,
            now,
            None,
            false,
        )
        .await
    }

    pub async fn connect_oauth_for_flow(
        &self,
        session_account_id: &str,
        client: &oauth::OAuthClientConfig,
        token: &OAuthTokenPayload,
        identity: &OAuthIdentity,
        now: &str,
        state: &str,
        adds_access: bool,
    ) -> Result<OAuthAccountConnection, AccountError> {
        self.connect_oauth_inner(
            session_account_id,
            client,
            token,
            identity,
            now,
            Some(state),
            adds_access,
        )
        .await
    }

    async fn connect_oauth_inner(
        &self,
        session_account_id: &str,
        client: &oauth::OAuthClientConfig,
        token: &OAuthTokenPayload,
        identity: &OAuthIdentity,
        now: &str,
        state: Option<&str>,
        adds_access: bool,
    ) -> Result<OAuthAccountConnection, AccountError> {
        let provider = client.provider;
        let normalized_email = identity.email.trim().to_lowercase();
        if normalized_email.is_empty() {
            return Err(AccountError::OAuthIdentityMissing);
        }

        wait_for_credentials().await?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // A later attempt for this account may have replaced this one meanwhile.
        if let Some(state) = state {
            if !super::oauth::flow_is_open(&mut transaction, state, session_account_id).await? {
                return Err(AccountError::OAuthFlowSuperseded);
            }
        }
        let session_account =
            load_stored_oauth_account_in_transaction(&mut transaction, session_account_id)
                .await?
                .ok_or(AccountError::NotFound)
                .and_then(decrypt_oauth_account)?;

        if !session_account.email.trim().is_empty()
            && !oauth_emails_match(provider, &session_account.email, &normalized_email)
        {
            return Err(AccountError::OAuthIdentityMismatch);
        }

        let matching = sqlx::query_as::<_, StoredOAuthAccount>(
            "SELECT id, display_name, email, provider, config
             FROM accounts
             WHERE lower(email) = lower(?) AND is_active = 1
             LIMIT 1",
        )
        .bind(&normalized_email)
        .fetch_optional(&mut *transaction)
        .await?
        .map(decrypt_oauth_account)
        .transpose()?;

        let result = if let Some(existing) = matching {
            ensure_oauth_compatible(&existing)?;
            let connection = update_oauth_account(
                &mut transaction,
                existing,
                client,
                token,
                identity,
                &normalized_email,
                now,
            )
            .await?;
            retire_oauth_placeholder(
                &mut transaction,
                &session_account,
                &connection.account_id,
                now,
            )
            .await?;
            connection
        } else if oauth_emails_match(provider, &session_account.email, &normalized_email) {
            ensure_oauth_compatible(&session_account)?;
            update_oauth_account(
                &mut transaction,
                session_account,
                client,
                token,
                identity,
                &normalized_email,
                now,
            )
            .await?
        } else {
            let connection = insert_oauth_account(
                &mut transaction,
                &session_account,
                client,
                token,
                identity,
                &normalized_email,
                now,
            )
            .await?;
            retire_oauth_placeholder(
                &mut transaction,
                &session_account,
                &connection.account_id,
                now,
            )
            .await?;
            connection
        };

        // Returning here drops the transaction, so working credentials stay.
        if adds_access && !result.has_refresh_token {
            return Err(AccountError::OAuthRefreshTokenMissing);
        }
        if let Some(state) = state {
            super::oauth::complete_exchange(&mut transaction, state, session_account_id, &result)
                .await?;
        }
        transaction.commit().await?;
        Ok(result)
    }
}

async fn load_stored_oauth_account(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Option<StoredOAuthAccount>, AccountError> {
    sqlx::query_as::<_, StoredOAuthAccount>(
        "SELECT id, display_name, email, provider, config
         FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

async fn load_stored_oauth_account_in_transaction(
    transaction: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> Result<Option<StoredOAuthAccount>, AccountError> {
    sqlx::query_as::<_, StoredOAuthAccount>(
        "SELECT id, display_name, email, provider, config
         FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(Into::into)
}

async fn wait_for_credentials() -> Result<(), AccountError> {
    crate::utils::crypto::wait_for_master_key()
        .await
        .map_err(|detail| AccountError::CredentialAccess { detail })
}

fn decrypt_oauth_account(
    mut account: StoredOAuthAccount,
) -> Result<StoredOAuthAccount, AccountError> {
    account.config = decrypt_account_config(&account.id, &account.config)
        .map_err(|detail| AccountError::CredentialAccess { detail })?
        .into_string();
    Ok(account)
}

fn encrypt_oauth_config(account_id: &str, config: &str) -> Result<String, AccountError> {
    encrypt_account_config(account_id, config)
        .map_err(|detail| AccountError::CredentialAccess { detail })
}

fn oauth_config_error(detail: String) -> AccountError {
    AccountError::OAuthConfiguration { detail }
}

async fn update_oauth_account(
    transaction: &mut Transaction<'_, Sqlite>,
    account: StoredOAuthAccount,
    client: &oauth::OAuthClientConfig,
    token: &OAuthTokenPayload,
    identity: &OAuthIdentity,
    normalized_email: &str,
    now: &str,
) -> Result<OAuthAccountConnection, AccountError> {
    let provider = client.provider;
    let config = oauth::merge_authorized_token_into_config(&account.config, client, token)
        .map_err(oauth_config_error)?;
    let stored_config = encrypt_oauth_config(&account.id, &config)?;
    // A renewed sign-in keeps the name the user may have edited; only the
    // first connection takes it from the provider profile.
    let display_name = if has_oauth_config(&account.config) {
        account.display_name.clone()
    } else {
        resolved_oauth_display_name(identity, &account.display_name, normalized_email)
    };
    sqlx::query(
        "UPDATE accounts
         SET display_name = ?, email = ?, provider = ?, config = ?, updated_at = ?,
             last_oauth_error = NULL, last_oauth_error_at = NULL
         WHERE id = ?",
    )
    .bind(display_name)
    .bind(normalized_email)
    .bind(provider.as_str())
    .bind(stored_config)
    .bind(now)
    .bind(&account.id)
    .execute(&mut **transaction)
    .await?;
    record_granted_scopes(transaction, &account.id, &config).await?;

    oauth_connection(&account.id, provider, &config)
}

async fn insert_oauth_account(
    transaction: &mut Transaction<'_, Sqlite>,
    session_account: &StoredOAuthAccount,
    client: &oauth::OAuthClientConfig,
    token: &OAuthTokenPayload,
    identity: &OAuthIdentity,
    normalized_email: &str,
    now: &str,
) -> Result<OAuthAccountConnection, AccountError> {
    let provider = client.provider;
    let id = format!("acc-{}", uuid::Uuid::new_v4());
    let config = oauth::merge_authorized_token_into_config("{}", client, token)
        .map_err(oauth_config_error)?;
    let stored_config = encrypt_oauth_config(&id, &config)?;
    let display_name =
        resolved_oauth_display_name(identity, &session_account.display_name, normalized_email);
    let color = next_account_color(&mut **transaction).await?;
    sqlx::query(
        "INSERT INTO accounts
         (id, display_name, email, provider, config, credentials_ref, sync_state, color,
          is_active, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(display_name)
    .bind(normalized_email)
    .bind(provider.as_str())
    .bind(stored_config)
    .bind(CREDENTIALS_REF)
    .bind("{}")
    .bind(color)
    .bind(now)
    .bind(now)
    .execute(&mut **transaction)
    .await?;
    record_granted_scopes(transaction, &id, &config).await?;

    oauth_connection(&id, provider, &config)
}

/// `false`: no such account.
pub(super) async fn add_dismissed_permissions(
    transaction: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    purposes: &[oauth::OAuthPurpose],
) -> Result<bool, sqlx::Error> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT permission_hint_dismissed FROM accounts WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut **transaction)
            .await?;
    let Some(stored) = stored else {
        return Ok(false);
    };
    let mut dismissed: Vec<&str> = stored.split_whitespace().collect();
    for purpose in purposes {
        if !dismissed.contains(&purpose.name()) {
            dismissed.push(purpose.name());
        }
    }
    sqlx::query("UPDATE accounts SET permission_hint_dismissed = ? WHERE id = ?")
        .bind(dismissed.join(" "))
        .bind(account_id)
        .execute(&mut **transaction)
        .await?;
    Ok(true)
}

/// Scopes are not secret. A plain copy lets the account list say which optional
/// permissions are missing without unsealing the credentials.
///
/// `true`: the recorded list changed.
pub(crate) async fn record_granted_scopes(
    transaction: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    config: &str,
) -> Result<bool, sqlx::Error> {
    let scope = oauth::load_stored_oauth(config)
        .ok()
        .and_then(|stored| stored.scope);
    let updated = sqlx::query(
        "UPDATE accounts SET oauth_granted_scopes = ?1
         WHERE id = ?2 AND oauth_granted_scopes IS NOT ?1",
    )
    .bind(scope)
    .bind(account_id)
    .execute(&mut **transaction)
    .await?;
    Ok(updated.rows_affected() > 0)
}

/// The first palette colour no active account wears yet, so a second account
/// does not arrive in the same blue as the first.
async fn next_account_color<'e, E>(executor: E) -> Result<&'static str, AccountError>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    let used: Vec<Option<String>> =
        sqlx::query_scalar("SELECT color FROM accounts WHERE is_active = 1")
            .fetch_all(executor)
            .await?;
    let taken = |candidate: &str| {
        used.iter()
            .flatten()
            .any(|color| color.eq_ignore_ascii_case(candidate))
    };
    Ok(ACCOUNT_COLORS
        .iter()
        .copied()
        .find(|candidate| !taken(candidate))
        .unwrap_or(ACCOUNT_COLORS[used.len() % ACCOUNT_COLORS.len()]))
}

/// Control characters would end up in a `From:` header.
fn valid_account_name(name: &str) -> bool {
    name.chars().count() <= MAX_ACCOUNT_NAME_CHARS && !name.chars().any(char::is_control)
}

pub fn valid_account_color(color: &str) -> bool {
    color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn valid_account_avatar(avatar: &str) -> bool {
    use base64::Engine as _;
    let Some(payload) = [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/webp;base64,",
    ]
    .iter()
    .find_map(|prefix| avatar.strip_prefix(prefix)) else {
        return false;
    };
    avatar.len() <= MAX_AVATAR_BYTES
        && base64::engine::general_purpose::STANDARD
            .decode(payload)
            .is_ok_and(|bytes| !bytes.is_empty())
}

fn oauth_connection(
    account_id: &str,
    provider: OAuthProvider,
    config: &str,
) -> Result<OAuthAccountConnection, AccountError> {
    let stored = oauth::load_stored_oauth(config).map_err(oauth_config_error)?;
    Ok(OAuthAccountConnection {
        account_id: account_id.to_string(),
        provider: provider.as_str().to_string(),
        has_refresh_token: stored
            .refresh_token
            .as_deref()
            .is_some_and(|token| !token.trim().is_empty()),
        expires_at: stored.expires_at,
        granted_scopes: oauth::granted_scopes(stored.scope.as_deref()),
    })
}

fn ensure_oauth_compatible(account: &StoredOAuthAccount) -> Result<(), AccountError> {
    if account.provider.eq_ignore_ascii_case(IMAP_PROVIDER)
        || serde_json::from_str::<serde_json::Value>(&account.config)
            .ok()
            .and_then(|value| value.get("imap").cloned())
            .is_some()
    {
        return Err(AccountError::OAuthImapConflict);
    }
    Ok(())
}

async fn retire_oauth_placeholder(
    transaction: &mut Transaction<'_, Sqlite>,
    session_account: &StoredOAuthAccount,
    retained_account_id: &str,
    now: &str,
) -> Result<(), AccountError> {
    if session_account.id == retained_account_id {
        return Ok(());
    }
    let message_count: i64 =
        sqlx::query_scalar("SELECT COUNT(1) FROM messages WHERE account_id = ?")
            .bind(&session_account.id)
            .fetch_one(&mut **transaction)
            .await?;
    if message_count > 0 || has_oauth_config(&session_account.config) {
        return Ok(());
    }
    sqlx::query("UPDATE accounts SET is_active = 0, updated_at = ? WHERE id = ?")
        .bind(now)
        .bind(&session_account.id)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// Whether a decrypted config already holds an OAuth grant.
fn has_oauth_config(config: &str) -> bool {
    serde_json::from_str::<OAuthConfigSnapshot>(config)
        .ok()
        .and_then(|snapshot| snapshot.oauth)
        .is_some()
}

fn oauth_emails_match(provider: OAuthProvider, left: &str, right: &str) -> bool {
    canonical_oauth_email(provider, left) == canonical_oauth_email(provider, right)
}

fn canonical_oauth_email(provider: OAuthProvider, email: &str) -> String {
    let normalized = email.trim().to_lowercase();
    let Some((local_part, domain)) = normalized.rsplit_once('@') else {
        return normalized;
    };
    match provider {
        OAuthProvider::Gmail if matches!(domain, "gmail.com" | "googlemail.com") => {
            format!("{}@gmail.com", local_part.replace('.', ""))
        }
        _ => normalized,
    }
}

fn resolved_oauth_display_name(
    identity: &OAuthIdentity,
    fallback_display_name: &str,
    email: &str,
) -> String {
    identity
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let fallback = fallback_display_name.trim();
            (!fallback.is_empty()).then_some(fallback.to_string())
        })
        .unwrap_or_else(|| {
            email
                .split('@')
                .next()
                .filter(|value| !value.is_empty())
                .unwrap_or("OAuth Account")
                .to_string()
        })
}

/// Where the incoming server's settings live. POP3 always nests; IMAP is
/// nested or flat, the shapes `ImapProvider` reads.
fn incoming_pointer(provider: &str, config: &serde_json::Value) -> &'static str {
    if provider == POP3_PROVIDER {
        "/pop3"
    } else if config.get("imap").is_some_and(serde_json::Value::is_object) {
        "/imap"
    } else {
        ""
    }
}

/// Where the SMTP block sits, in the order `ImapProvider` and `Pop3Provider`
/// read it: the root `smtp`, then one nested in the incoming block, else the
/// flat `smtp_*` keys of the incoming block.
fn smtp_pointer(incoming: &str, config: &serde_json::Value) -> String {
    let is_object = |pointer: &str| {
        config
            .pointer(pointer)
            .is_some_and(serde_json::Value::is_object)
    };
    if is_object("/smtp") {
        "/smtp".to_string()
    } else if is_object(&format!("{incoming}/smtp")) {
        format!("{incoming}/smtp")
    } else {
        String::new()
    }
}

fn read_security(block: Option<&serde_json::Value>, key: &str) -> Option<MailSecurity> {
    block
        .and_then(|block| block.get(key))
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

fn stated_security(provider: &str, config: &serde_json::Value) -> ConnectionSecurity {
    let incoming = incoming_pointer(provider, config);
    let incoming_block = if incoming.is_empty() {
        Some(config)
    } else {
        config.pointer(incoming)
    };
    // The provider's order for SMTP: root block, then the incoming block's own
    // `smtp`, then the flat key.
    let smtp_security = read_security(config.pointer("/smtp"), "security")
        .or_else(|| read_security(config.pointer(&format!("{incoming}/smtp")), "security"))
        .or_else(|| read_security(incoming_block, "smtp_security"));
    ConnectionSecurity {
        incoming: read_security(incoming_block, "security"),
        smtp: smtp_security,
    }
}

/// Read off the provider's own parse, so it cannot disagree with what the
/// next connection does. An unreadable config has nothing to report.
fn stored_plaintext(provider: &str, config: &str) -> AccountPlaintext {
    if provider == POP3_PROVIDER {
        Pop3Provider::from_account_config(config, "")
            .ok()
            .and_then(|parsed| parsed.config)
            .map(|cfg| AccountPlaintext {
                incoming: !cfg.tls,
                smtp: !cfg.smtp.tls,
            })
    } else {
        ImapProvider::from_account_config(config, "")
            .ok()
            .and_then(|parsed| parsed.config)
            .map(|cfg| AccountPlaintext {
                incoming: !cfg.tls,
                smtp: !cfg.smtp.tls,
            })
    }
    .unwrap_or_default()
}

/// Set (or clear, for `None`) the stated security of both servers. Naming a
/// security drops a stored `tls: false`: the two together contradict, and the
/// stated one is the user's choice.
fn config_with_security(
    provider: &str,
    config: &str,
    security: ConnectionSecurity,
) -> Result<String, AccountError> {
    let mut value: serde_json::Value =
        serde_json::from_str(config).map_err(|_| AccountError::ConfigurationInvalid)?;
    let incoming = incoming_pointer(provider, &value);
    let mut smtp = smtp_pointer(incoming, &value);
    // A POP3 account reads only a nested SMTP block: make one to hold a choice.
    if provider == POP3_PROVIDER && smtp.is_empty() && security.smtp.is_some() {
        value["smtp"] = serde_json::json!({});
        smtp = "/smtp".to_string();
    }
    let pop3_without_smtp = provider == POP3_PROVIDER && smtp.is_empty();
    let (smtp_key, tls_key) = if smtp.is_empty() {
        ("smtp_security", "smtp_tls")
    } else {
        ("security", "tls")
    };
    let apply = |value: &mut serde_json::Value,
                 pointer: &str,
                 key: &str,
                 tls_key: &str,
                 choice: Option<MailSecurity>|
     -> Result<(), AccountError> {
        let block = if pointer.is_empty() {
            Some(value)
        } else {
            value.pointer_mut(pointer)
        }
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(AccountError::ConfigurationInvalid)?;
        match choice {
            Some(choice) => {
                block.insert(key.to_string(), serde_json::json!(choice));
                if block.get(tls_key) == Some(&serde_json::Value::Bool(false)) {
                    block.remove(tls_key);
                }
            }
            None => {
                block.remove(key);
            }
        }
        Ok(())
    };
    apply(&mut value, incoming, "security", "tls", security.incoming)?;
    let smtp_target = if smtp.is_empty() {
        incoming
    } else {
        smtp.as_str()
    };
    if !pop3_without_smtp {
        apply(&mut value, smtp_target, smtp_key, tls_key, security.smtp)?;
        if security.smtp.is_none() {
            // Automatic: no explicit mode may survive in any place the
            // provider would inherit one from.
            for place in [format!("{incoming}/smtp"), "/smtp".to_string()] {
                if let Some(block) = value.pointer_mut(&place).and_then(|b| b.as_object_mut()) {
                    block.remove("security");
                }
            }
            let owner = if incoming.is_empty() {
                Some(&mut value)
            } else {
                value.pointer_mut(incoming)
            };
            if let Some(block) = owner.and_then(serde_json::Value::as_object_mut) {
                block.remove("smtp_security");
            }
        }
        if security.smtp.is_some() {
            // The provider falls back through every one of these for `tls`;
            // a stale `false` in a lower one would contradict the new mode.
            let mut places = vec![format!("{incoming}/smtp"), "/smtp".to_string()];
            places.retain(|place| {
                value
                    .pointer(place)
                    .is_some_and(serde_json::Value::is_object)
            });
            for place in places {
                if let Some(block) = value.pointer_mut(&place).and_then(|b| b.as_object_mut()) {
                    block.remove("tls");
                }
            }
            let owner = if incoming.is_empty() {
                Some(&mut value)
            } else {
                value.pointer_mut(incoming)
            };
            if let Some(block) = owner.and_then(serde_json::Value::as_object_mut) {
                block.remove("smtp_tls");
            }
        }
    }
    Ok(value.to_string())
}

/// The new password a prepared change carries for its incoming server.
fn incoming_password(provider: &str, config: &str) -> Result<String, AccountError> {
    let value: serde_json::Value =
        serde_json::from_str(config).map_err(|_| AccountError::ConfigurationInvalid)?;
    value
        .pointer(&format!("{}/password", incoming_pointer(provider, &value)))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or(AccountError::ConfigurationInvalid)
}

/// Put `password` where the incoming server reads it. SMTP follows where it
/// reused the old password; one of its own stays, and none means it already
/// falls back to the incoming password.
fn config_with_password(
    provider: &str,
    config: &str,
    password: &str,
) -> Result<String, AccountError> {
    let mut value: serde_json::Value = if config.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(config).map_err(|_| AccountError::ConfigurationInvalid)?
    };
    if !value.is_object() {
        return Err(AccountError::ConfigurationInvalid);
    }
    let incoming = incoming_pointer(provider, &value);
    let old = value
        .pointer(&format!("{incoming}/password"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    let mut targets = vec![(incoming.to_string(), "password")];
    for (parent, field) in [
        ("/smtp".to_string(), "password"),
        (format!("{incoming}/smtp"), "password"),
        (String::new(), "smtp_password"),
    ] {
        let current = value
            .pointer(&format!("{parent}/{field}"))
            .and_then(serde_json::Value::as_str);
        if current.is_some()
            && current == old.as_deref()
            && !targets.contains(&(parent.clone(), field))
        {
            targets.push((parent, field));
        }
    }
    for (parent, field) in targets {
        value
            .pointer_mut(&parent)
            .and_then(serde_json::Value::as_object_mut)
            .ok_or(AccountError::ConfigurationInvalid)?
            .insert(field.to_string(), serde_json::Value::from(password));
    }
    Ok(value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("memory db");
        crate::db::init(&pool).await.expect("migrations");
        pool
    }

    async fn insert_plain_account(pool: &SqlitePool, id: &str, color: &str) {
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, color, is_active,
              created_at, updated_at)
             VALUES (?, 'A', ?, 'imap', '{}', '', ?, 1, '2026-01-01', '2026-01-01')",
        )
        .bind(id)
        .bind(format!("{id}@example.test"))
        .bind(color)
        .execute(pool)
        .await
        .expect("account");
    }

    #[tokio::test]
    async fn a_new_account_takes_the_first_colour_nobody_wears() {
        let pool = pool().await;
        assert_eq!(
            next_account_color(&pool).await.expect("colour"),
            DEFAULT_COLOR
        );
        insert_plain_account(&pool, "acc-a", "#55A6FF").await;
        insert_plain_account(&pool, "acc-b", ACCOUNT_COLORS[2]).await;
        assert_eq!(
            next_account_color(&pool).await.expect("colour"),
            ACCOUNT_COLORS[1]
        );
    }

    #[tokio::test]
    async fn colour_and_picture_are_validated_and_listed() {
        let pool = pool().await;
        insert_plain_account(&pool, "acc-a", DEFAULT_COLOR).await;
        let repository = AccountRepository::new(&pool);

        repository
            .set_color("acc-a", "#F06898")
            .await
            .expect("colour");
        assert!(matches!(
            repository.set_color("acc-a", "red").await,
            Err(AccountError::ColorInvalid)
        ));
        assert!(matches!(
            repository.set_color("missing", "#123456").await,
            Err(AccountError::NotFound)
        ));

        let picture = "data:image/png;base64,iVBORw0KGgo=";
        repository
            .set_avatar("acc-a", Some(picture))
            .await
            .expect("picture");
        for refused in [
            "data:image/svg+xml;base64,PHN2Zz4=",
            "https://example.test/me.png",
            "data:image/png;base64,not base64!",
        ] {
            assert!(matches!(
                repository.set_avatar("acc-a", Some(refused)).await,
                Err(AccountError::AvatarInvalid)
            ));
        }
        let oversized = format!("data:image/png;base64,{}", "A".repeat(MAX_AVATAR_BYTES));
        assert!(matches!(
            repository.set_avatar("acc-a", Some(&oversized)).await,
            Err(AccountError::AvatarInvalid)
        ));

        let listed = repository.list_active().await.expect("accounts");
        assert_eq!(listed[0].color.as_deref(), Some("#f06898"));
        assert_eq!(listed[0].avatar.as_deref(), Some(picture));

        repository.set_avatar("acc-a", None).await.expect("cleared");
        let listed = repository.list_active().await.expect("accounts");
        assert_eq!(listed[0].avatar, None);
    }

    /// Seed one account with a row in every table that hangs off it.
    async fn seed_account_with_dependents(pool: &SqlitePool, id: &str, email: &str) {
        let now = "2026-01-01T00:00:00Z";
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, is_active,
              created_at, updated_at)
             VALUES (?, 'A', ?, 'imap', '{}', '', 1, ?, ?)",
        )
        .bind(id)
        .bind(email)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES (?, ?, 'Inbox', 'INBOX', 'inbox', ?, ?)",
        )
        .bind(format!("{id}-folder"))
        .bind(id)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, message_count, unread_count,
              created_at, updated_at)
             VALUES (?, ?, 'Subject', ?, 1, 0, ?, ?)",
        )
        .bind(format!("{id}-thread"))
        .bind(id)
        .bind(now)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("thread");
        for suffix in ["m1", "m2"] {
            sqlx::query(
                "INSERT INTO messages
                 (id, account_id, folder_id, thread_id, from_address, to_addresses, subject,
                  body_text, date, is_read, created_at, updated_at)
                 VALUES (?, ?, ?, ?, 'sender@example.test', '[]', 'Betreff', 'Zebrafisch',
                         ?, 0, ?, ?)",
            )
            .bind(format!("{id}-{suffix}"))
            .bind(id)
            .bind(format!("{id}-folder"))
            .bind(format!("{id}-thread"))
            .bind(now)
            .bind(now)
            .bind(now)
            .execute(pool)
            .await
            .expect("message");
        }
        sqlx::query(
            "INSERT INTO attachments
             (id, message_id, filename, content_type, size, is_inline, created_at)
             VALUES (?, ?, 'bericht.pdf', 'application/pdf', 12, 0, ?)",
        )
        .bind(format!("{id}-att"))
        .bind(format!("{id}-m1"))
        .bind(now)
        .execute(pool)
        .await
        .expect("attachment");
        sqlx::query(
            "INSERT INTO workflow_events (id, thread_id, from_state, to_state, reason, created_at)
             VALUES (?, ?, 'inbox', 'done', 'test', ?)",
        )
        .bind(format!("{id}-event"))
        .bind(format!("{id}-thread"))
        .bind(now)
        .execute(pool)
        .await
        .expect("workflow event");
    }

    async fn count_for(pool: &SqlitePool, table: &str, column: &str, value: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?"))
            .bind(value)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|err| panic!("count {table}: {err}"))
    }

    /// Removing an account used to leave every byte of it in the file.
    #[tokio::test]
    async fn deleting_an_account_removes_every_dependent_row() {
        let pool = pool().await;
        seed_account_with_dependents(&pool, "acc-gone", "gone@example.test").await;

        let indexed_before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?")
                .bind("Zebrafisch")
                .fetch_one(&pool)
                .await
                .expect("fts before");
        assert_eq!(indexed_before, 2);

        let folder_id: String =
            sqlx::query_scalar("SELECT id FROM folders WHERE account_id = 'acc-gone' LIMIT 1")
                .fetch_one(&pool)
                .await
                .expect("a seeded folder");
        sqlx::query(
            "INSERT INTO imap_flag_reads_owed (account_id, folder_remote_id, uid, created_at)
             VALUES ('acc-gone', 'INBOX', 7, '')",
        )
        .execute(&pool)
        .await
        .expect("owed row");
        sqlx::query("INSERT INTO app_settings (key, value, updated_at) VALUES (?, '{}', '')")
            .bind(format!("imap_target_rebuild.{folder_id}"))
            .execute(&pool)
            .await
            .expect("marker");

        AccountRepository::new(&pool)
            .delete("acc-gone")
            .await
            .expect("delete account");

        let marker: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM app_settings WHERE key LIKE 'imap_target_rebuild.%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, 0, "a rebuild marker outlived its account");
        assert_eq!(
            count_for(&pool, "imap_flag_reads_owed", "account_id", "acc-gone").await,
            0
        );

        for (table, column) in [
            ("accounts", "id"),
            ("messages", "account_id"),
            ("threads", "account_id"),
            ("folders", "account_id"),
            ("message_search_projection", "account_id"),
        ] {
            assert_eq!(
                count_for(&pool, table, column, "acc-gone").await,
                0,
                "{table} still holds rows"
            );
        }
        assert_eq!(
            count_for(&pool, "attachments", "message_id", "acc-gone-m1").await,
            0
        );
        assert_eq!(
            count_for(&pool, "workflow_events", "thread_id", "acc-gone-thread").await,
            0
        );

        let indexed_after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?")
                .bind("Zebrafisch")
                .fetch_one(&pool)
                .await
                .expect("fts after");
        assert_eq!(
            indexed_after, 0,
            "the search index still answers for the account"
        );
    }

    #[tokio::test]
    async fn deleting_one_account_leaves_the_other_untouched() {
        let pool = pool().await;
        seed_account_with_dependents(&pool, "acc-gone", "gone@example.test").await;
        seed_account_with_dependents(&pool, "acc-kept", "kept@example.test").await;

        AccountRepository::new(&pool)
            .delete("acc-gone")
            .await
            .expect("delete account");

        assert_eq!(count_for(&pool, "accounts", "id", "acc-kept").await, 1);
        assert_eq!(
            count_for(&pool, "messages", "account_id", "acc-kept").await,
            2
        );
        assert_eq!(
            count_for(&pool, "attachments", "message_id", "acc-kept-m1").await,
            1
        );
        assert_eq!(
            count_for(&pool, "message_search_projection", "account_id", "acc-kept").await,
            2
        );
    }

    #[tokio::test]
    async fn deleting_an_unknown_account_is_not_found() {
        let pool = pool().await;
        assert!(matches!(
            AccountRepository::new(&pool).delete("acc-nope").await,
            Err(AccountError::NotFound)
        ));
    }

    /// A recovered account is an existing one with mail attached. Storing its
    /// confirmed certificate must not be able to cost it that mail.
    #[tokio::test]
    async fn a_failed_pin_write_leaves_a_recovered_account_and_its_mail_alone() {
        use crate::providers::tls_trust::{
            self, record_refusal_for_tests, Endpoint, MailProtocol, PinOwner,
        };
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let input = |host: &str| CreateEmailAccount {
            display_name: "Personal".into(),
            label: None,
            email: "bridge@example.test".into(),
            provider: "imap".into(),
            config: Some(
                serde_json::json!({ "imap": { "host": host, "port": 1143, "password": "pw" } }),
            ),
        };
        let old = repository
            .create_email(input("old.example.test"))
            .await
            .unwrap();
        sqlx::raw_sql(&format!(
            "UPDATE accounts SET last_oauth_error = '{reset}' WHERE id = '{id}';
             INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('f', '{id}', 'Inbox', 'INBOX', 'inbox', 'INBOX', '', '');
             INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
             VALUES ('t', '{id}', 'Kept', '2026-01-01', 'inbox', 'inbox', '', '');
             INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, created_at, updated_at)
             VALUES ('m', '{id}', 'f', 't', 'a@example.test', '[]', '2026-01-01', '1', '', '');",
            reset = crate::credentials_reset::CREDENTIALS_RESET_ERROR,
            id = old.id,
        ))
        .execute(&pool)
        .await
        .unwrap();

        // The person confirmed the local certificate while setting up again.
        let endpoint = Endpoint::new(
            Some(PinOwner::Setup("recovery".into())),
            MailProtocol::Imap,
            "127.0.0.1",
            1143,
        );
        let refusal = record_refusal_for_tests(endpoint.clone(), "AB:CD");
        tls_trust::pin(&pool, &endpoint, "AB:CD", &refusal)
            .await
            .unwrap();
        let endpoints = [(MailProtocol::Imap, "127.0.0.1".to_string(), 1143)];
        let adoption = || PinAdoption {
            setup_id: "recovery",
            endpoints: &endpoints,
        };

        sqlx::raw_sql(
            "CREATE TRIGGER no_pins BEFORE INSERT ON tls_certificate_pins
             BEGIN SELECT RAISE(ABORT, 'disk full'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let failed = repository
            .create_email_adopting_pins(input("127.0.0.1"), Some(adoption()))
            .await;
        assert!(matches!(failed, Err(AccountError::PinsNotStored { .. })));
        let (accounts, mail, marker, config): (i64, i64, Option<String>, String) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM accounts),
                    (SELECT COUNT(*) FROM messages WHERE account_id = ?1),
                    (SELECT last_oauth_error FROM accounts WHERE id = ?1),
                    (SELECT config FROM accounts WHERE id = ?1)",
        )
        .bind(&old.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((accounts, mail), (1, 1), "the account and its mail stay");
        assert_eq!(
            marker.as_deref(),
            Some(crate::credentials_reset::CREDENTIALS_RESET_ERROR),
            "not reactivated"
        );
        assert!(decrypt_account_config(&old.id, &config)
            .unwrap()
            .contains("old.example.test"));

        // The confirmation is still pending: adding the account again works.
        sqlx::raw_sql("DROP TRIGGER no_pins")
            .execute(&pool)
            .await
            .unwrap();
        let again = repository
            .create_email_adopting_pins(input("127.0.0.1"), Some(adoption()))
            .await
            .unwrap();
        assert_eq!(again.id, old.id);
        let (mail, pins): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM messages WHERE account_id = ?1),
                    (SELECT COUNT(*) FROM tls_certificate_pins WHERE account_id = ?1)",
        )
        .bind(&old.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((mail, pins), (1, 1));
    }

    #[tokio::test]
    async fn adding_a_mailbox_again_after_a_credentials_reset_keeps_its_account() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let input = |host: &str| CreateEmailAccount {
            display_name: "Personal".into(),
            label: None,
            email: "Person@Example.test".into(),
            provider: "imap".into(),
            config: Some(serde_json::json!({ "imap": { "host": host, "password": "pw" } })),
        };
        let first = repository
            .create_email(input("old.example.test"))
            .await
            .unwrap();
        sqlx::query("UPDATE accounts SET last_oauth_error = ? WHERE id = ?")
            .bind(crate::credentials_reset::CREDENTIALS_RESET_ERROR)
            .bind(&first.id)
            .execute(&pool)
            .await
            .unwrap();

        let again = repository
            .create_email(input("new.example.test"))
            .await
            .unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(again.last_oauth_error, None);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let stored: String = sqlx::query_scalar("SELECT config FROM accounts WHERE id = ?")
            .bind(&first.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        let config = decrypt_account_config(&first.id, &stored).unwrap();
        assert!(config.contains("new.example.test"));

        // An OAuth setup never takes the account over: cancelling it must not
        // be able to deactivate the existing mailbox.
        sqlx::query("UPDATE accounts SET last_oauth_error = ?, provider = 'gmail' WHERE id = ?")
            .bind(crate::credentials_reset::CREDENTIALS_RESET_ERROR)
            .bind(&first.id)
            .execute(&pool)
            .await
            .unwrap();
        let oauth = repository
            .create_email(CreateEmailAccount {
                provider: "gmail".into(),
                config: None,
                ..input("unused.example.test")
            })
            .await
            .unwrap();
        assert_ne!(oauth.id, first.id);
        let (active, marker): (i64, Option<String>) =
            sqlx::query_as("SELECT is_active, last_oauth_error FROM accounts WHERE id = ?")
                .bind(&first.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(active, 1);
        assert_eq!(
            marker.as_deref(),
            Some(crate::credentials_reset::CREDENTIALS_RESET_ERROR)
        );
        sqlx::query("UPDATE accounts SET provider = 'imap', last_oauth_error = NULL WHERE id = ?")
            .bind(&first.id)
            .execute(&pool)
            .await
            .unwrap();

        // Without the reset marker the same address is simply a second account.
        let second = repository
            .create_email(input("other.example.test"))
            .await
            .unwrap();
        assert_ne!(second.id, first.id);
    }

    #[tokio::test]
    async fn the_sent_copy_mode_round_trips_through_the_encrypted_config() {
        use crate::providers::imap::SentCopyMode;
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let created = repository
            .create_email(CreateEmailAccount {
                display_name: "Personal".into(),
                label: None,
                email: "person@example.test".into(),
                provider: "imap".into(),
                config: Some(serde_json::json!({
                    "imap": { "host": "imap.example.test", "password": "pw",
                              "smtp": { "host": "smtp.example.test", "sent_copy": "skip" } }
                })),
            })
            .await
            .expect("create account");
        assert_eq!(
            repository.sent_copy_mode(&created.id).await.unwrap(),
            SentCopyMode::Skip
        );
        repository
            .set_sent_copy_mode(&created.id, SentCopyMode::Append)
            .await
            .unwrap();
        assert_eq!(
            repository.sent_copy_mode(&created.id).await.unwrap(),
            SentCopyMode::Append
        );
        repository
            .set_sent_copy_mode(&created.id, SentCopyMode::Auto)
            .await
            .unwrap();
        assert_eq!(
            repository.sent_copy_mode(&created.id).await.unwrap(),
            SentCopyMode::Auto
        );
        let connection = repository
            .load_active_imap_connection(&created.id)
            .await
            .expect("password and hosts survive");
        assert!(connection.config.contains("smtp.example.test"));
    }

    #[tokio::test]
    async fn create_encrypts_config_at_rest() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let secret = serde_json::json!({
            "imap": {
                "host": "imap.example.test",
                "password": "not-readable-at-rest"
            }
        });

        let created = AccountRepository::new(&pool)
            .create_email(CreateEmailAccount {
                display_name: "Personal".into(),
                label: None,
                email: "person@example.test".into(),
                provider: "imap".into(),
                config: Some(secret.clone()),
            })
            .await
            .expect("create account");
        let stored: String = sqlx::query_scalar("SELECT config FROM accounts WHERE id = ?")
            .bind(&created.id)
            .fetch_one(&pool)
            .await
            .expect("stored config");

        assert!(stored.starts_with("enc:v2:"));
        assert!(!stored.contains("not-readable-at-rest"));
        assert!(created.id.starts_with("acc-"));
        assert_eq!(created.kind, "email");
        assert_eq!(created.color.as_deref(), Some(DEFAULT_COLOR));
        assert_eq!(created.sync_status.as_deref(), Some("idle"));
        assert_eq!(created.last_oauth_error, None);

        let defaults: (String, String, String, i64, String, String) = sqlx::query_as(
            "SELECT credentials_ref, sync_state, color, is_active, kind, sync_status
             FROM accounts WHERE id = ?",
        )
        .bind(&created.id)
        .fetch_one(&pool)
        .await
        .expect("stored defaults");
        assert_eq!(
            defaults,
            (
                CREDENTIALS_REF.to_string(),
                "{}".to_string(),
                DEFAULT_COLOR.to_string(),
                1,
                "email".to_string(),
                "idle".to_string(),
            )
        );

        let connection = AccountRepository::new(&pool)
            .load_active_imap_connection(&created.id)
            .await
            .expect("connection account");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&connection.config).expect("plain config"),
            secret
        );
    }

    fn replaced(provider: &str, config: serde_json::Value) -> serde_json::Value {
        let next = config_with_password(provider, &config.to_string(), "new-secret")
            .expect("replace password");
        serde_json::from_str(&next).expect("json")
    }

    #[test]
    fn password_replacement_follows_every_config_shape() {
        // Nested IMAP, SMTP sharing the old password: both move.
        assert_eq!(
            replaced(
                "imap",
                serde_json::json!({
                    "imap": { "host": "imap.example.test", "password": "old" },
                    "smtp": { "host": "smtp.example.test", "password": "old" }
                })
            ),
            serde_json::json!({
                "imap": { "host": "imap.example.test", "password": "new-secret" },
                "smtp": { "host": "smtp.example.test", "password": "new-secret" }
            })
        );
        // An SMTP password of its own stays.
        assert_eq!(
            replaced(
                "imap",
                serde_json::json!({
                    "imap": { "password": "old", "smtp": { "password": "relay" } }
                })
            ),
            serde_json::json!({
                "imap": { "password": "new-secret", "smtp": { "password": "relay" } }
            })
        );
        // Flat IMAP with the SMTP password beside it.
        assert_eq!(
            replaced(
                "imap",
                serde_json::json!({ "host": "h", "password": "old", "smtp_password": "old" })
            ),
            serde_json::json!({ "host": "h", "password": "new-secret", "smtp_password": "new-secret" })
        );
        // POP3 is always nested; SMTP without a password already falls back.
        assert_eq!(
            replaced(
                "pop3",
                serde_json::json!({ "pop3": { "host": "h", "password": "old" }, "smtp": { "host": "s" } })
            ),
            serde_json::json!({ "pop3": { "host": "h", "password": "new-secret" }, "smtp": { "host": "s" } })
        );
        assert!(matches!(
            config_with_password("pop3", "{}", "x"),
            Err(AccountError::ConfigurationInvalid)
        ));
    }

    #[tokio::test]
    async fn password_change_is_stored_encrypted_and_refused_for_oauth_accounts() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let created = repository
            .create_email(CreateEmailAccount {
                display_name: "Work".into(),
                label: None,
                email: "person@example.test".into(),
                provider: "imap".into(),
                config: Some(serde_json::json!({
                    "imap": { "host": "imap.example.test", "password": "rejected" }
                })),
            })
            .await
            .expect("create account");

        let change = repository
            .prepare_password_change(&created.id, "accepted")
            .await
            .expect("prepare change");
        assert_eq!(change.provider, "imap");
        assert_eq!(change.email, "person@example.test");
        repository
            .store_password_change(&change)
            .await
            .expect("store change");

        let stored: String = sqlx::query_scalar("SELECT config FROM accounts WHERE id = ?")
            .bind(&created.id)
            .fetch_one(&pool)
            .await
            .expect("stored config");
        assert!(stored.starts_with("enc:v2:"));
        assert!(!stored.contains("accepted"));
        let connection = repository
            .load_active_imap_connection(&created.id)
            .await
            .expect("connection");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&connection.config).expect("json")["imap"]
                ["password"],
            "accepted"
        );

        let oauth = repository
            .create_email(CreateEmailAccount {
                display_name: "Mail".into(),
                label: None,
                email: "person@gmail.example".into(),
                provider: "gmail".into(),
                config: None,
            })
            .await
            .expect("create oauth account");
        assert!(matches!(
            repository.prepare_password_change(&oauth.id, "x").await,
            Err(AccountError::NoPassword)
        ));
    }

    #[tokio::test]
    async fn password_change_keeps_groupware_settings_saved_during_the_login_check() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let created = repository
            .create_email(CreateEmailAccount {
                display_name: "Work".into(),
                label: None,
                email: "person@example.test".into(),
                provider: "imap".into(),
                config: Some(serde_json::json!({
                    "imap": { "host": "imap.example.test", "password": "rejected" },
                    "smtp": { "host": "smtp.example.test", "password": "rejected" }
                })),
            })
            .await
            .expect("create account");
        let change = repository
            .prepare_password_change(&created.id, "accepted")
            .await
            .expect("prepare change");
        // configure_groupware saves while the new password is checked online.
        repository
            .update_dav_config(
                &created.id,
                Some(crate::providers::dav::DavConfig {
                    server: "https://dav.example.test".into(),
                    username: "person".into(),
                    password: "dav-only".into(),
                }),
                None,
                true,
            )
            .await
            .expect("save groupware");
        repository
            .store_password_change(&change)
            .await
            .expect("store change");

        let connection = repository
            .load_active_imap_connection(&created.id)
            .await
            .expect("connection");
        let stored: serde_json::Value = serde_json::from_str(&connection.config).expect("json");
        assert_eq!(stored["imap"]["password"], "accepted");
        assert_eq!(stored["smtp"]["password"], "accepted");
        assert_eq!(stored["caldav"]["server"], "https://dav.example.test");
        assert_eq!(stored["caldav"]["password"], "dav-only");
    }

    #[tokio::test]
    async fn create_without_config_returns_an_empty_plaintext_view() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;

        let created = AccountRepository::new(&pool)
            .create_email(CreateEmailAccount {
                display_name: "Empty".into(),
                label: None,
                email: "empty@example.test".into(),
                provider: "imap".into(),
                config: None,
            })
            .await
            .expect("create account");
        let connection = AccountRepository::new(&pool)
            .load_active_imap_connection(&created.id)
            .await
            .expect("connection account");

        assert_eq!(connection.config.as_str(), "{}");
    }

    #[tokio::test]
    async fn provider_config_decrypts_stored_credentials_and_returns_none_for_missing_accounts() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let plain_config = r#"{"oauth":{"refresh_token":"secret-refresh-token"}}"#;
        let encrypted_config =
            encrypt_account_config("acc-provider", plain_config).expect("encrypt config");
        sqlx::query(
            "INSERT INTO accounts
                (id, display_name, email, provider, config, credentials_ref,
                 sync_state, color, is_active, created_at, updated_at)
             VALUES ('acc-provider', 'Provider', 'provider@example.test', 'gmail', ?,
                     'encrypted-in-config', '{}', '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .bind(&encrypted_config)
        .execute(&pool)
        .await
        .expect("provider account");

        let provider_config = AccountRepository::new(&pool)
            .load_provider_config("acc-provider")
            .await
            .expect("provider config")
            .expect("existing provider account");
        assert_eq!(provider_config.provider, "gmail");
        assert_eq!(provider_config.config.as_str(), plain_config);

        let missing = AccountRepository::new(&pool)
            .load_provider_config("missing-account")
            .await
            .expect("missing provider config");
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn active_oauth_config_listing_decrypts_config_and_fails_on_bad_ciphertext() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let plain_config = r#"{"oauth":{"refresh_token":"secret-refresh-token"}}"#;
        let encrypted_config =
            encrypt_account_config("active-oauth", plain_config).expect("encrypt config");
        sqlx::query(
            "INSERT INTO accounts
                (id, display_name, email, provider, config, credentials_ref,
                 sync_state, color, is_active, created_at, updated_at)
             VALUES ('active-oauth', 'Provider', 'provider@example.test', 'gmail', ?,
                     'encrypted-in-config', '{}', '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .bind(&encrypted_config)
        .execute(&pool)
        .await
        .expect("provider account");

        let configs = AccountRepository::new(&pool)
            .list_active_oauth_configs()
            .await
            .expect("list oauth configs");
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].id, "active-oauth");
        assert_eq!(configs[0].provider, "gmail");
        assert_eq!(configs[0].config.as_str(), plain_config);

        sqlx::query(
            "INSERT INTO accounts
                (id, display_name, email, provider, config, credentials_ref,
                 sync_state, color, is_active, created_at, updated_at)
             VALUES ('bad-oauth', 'Bad', 'bad@example.test', 'outlook', 'enc:v1:AAAA:BBBB',
                     'encrypted-in-config', '{}', '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("bad provider account");
        let result = AccountRepository::new(&pool)
            .list_active_oauth_configs()
            .await;
        assert!(matches!(result, Err(AccountError::CredentialAccess { .. })));
    }

    #[tokio::test]
    async fn existence_and_primary_identity_checks_are_account_scoped() {
        let pool = pool().await;
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, sync_state,
              color, is_active, created_at, updated_at)
             VALUES ('identity', 'Identity', ' Person@Example.Test ', 'imap', '{}', '', '{}',
                     '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repository = AccountRepository::new(&pool);
        assert!(repository.exists("identity").await.unwrap());
        assert!(!repository.exists("missing").await.unwrap());
        assert!(repository
            .owns_primary_identity("identity", "person@example.test")
            .await
            .unwrap());
        assert!(!repository
            .owns_primary_identity("missing", "person@example.test")
            .await
            .unwrap());
        assert_eq!(
            repository
                .primary_email("identity")
                .await
                .unwrap()
                .as_deref(),
            Some(" Person@Example.Test ")
        );
        assert_eq!(repository.primary_email("missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn calendar_accessors_keep_account_selection_and_credentials_in_the_repository() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        for (id, provider, created_at) in [
            ("gmail-first", "gmail", "2026-01-01"),
            ("imap", "imap", "2026-01-02"),
            ("gmail-last", "gmail", "2026-01-03"),
        ] {
            let config = encrypt_account_config(id, &format!(r#"{{"id":"{id}"}}"#)).unwrap();
            sqlx::query(
                "INSERT INTO accounts
                    (id, display_name, email, provider, config, credentials_ref, sync_state,
                     color, is_active, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, '', '{}', '#123456', 1, ?, ?)",
            )
            .bind(id)
            .bind(id)
            .bind(format!("{id}@example.test"))
            .bind(provider)
            .bind(config)
            .bind(created_at)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        let repository = AccountRepository::new(&pool);
        assert_eq!(
            repository.first_active_id().await.unwrap().as_deref(),
            Some("gmail-first")
        );
        assert_eq!(
            repository.identity("imap").await.unwrap().email,
            "imap@example.test"
        );
        assert_eq!(
            repository
                .calendar_connection("imap")
                .await
                .unwrap()
                .config
                .as_str(),
            r#"{"id":"imap"}"#
        );
        let gmail = repository
            .list_active_gmail_calendar_accounts(None)
            .await
            .unwrap();
        assert_eq!(
            gmail
                .iter()
                .map(|account| account.id.as_str())
                .collect::<Vec<_>>(),
            vec!["gmail-first", "gmail-last"]
        );
        assert_eq!(
            repository
                .list_active_gmail_calendar_accounts(Some("gmail-last"))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(repository
            .list_active_gmail_calendar_accounts(Some("imap"))
            .await
            .unwrap()
            .is_empty());
    }

    async fn insert_oauth_fixture(pool: &SqlitePool, id: &str, email: &str, config: &str) {
        let stored = encrypt_account_config(id, config).unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, sync_state,
              color, is_active, created_at, updated_at)
             VALUES (?, 'Existing', ?, 'gmail', ?, 'encrypted-in-config', '{}',
                     '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .bind(id)
        .bind(email)
        .bind(stored)
        .execute(pool)
        .await
        .unwrap();
    }

    fn oauth_config(refresh_token: &str, access_token: &str) -> String {
        serde_json::json!({
            "oauth": {
                "provider": "gmail",
                "client_id": "client",
                "redirect_uri": "http://127.0.0.1/oauth/callback",
                "access_token": access_token,
                "refresh_token": refresh_token,
                "expires_at": "2026-01-01T00:00:00Z"
            }
        })
        .to_string()
    }

    fn oauth_client(client_id: &str) -> oauth::OAuthClientConfig {
        oauth::OAuthClientConfig {
            provider: OAuthProvider::Gmail,
            client_id: client_id.into(),
            client_secret: Some("desktop-fixture".into()),
            redirect_uri: "http://127.0.0.1:49152/oauth/callback".into(),
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            scopes: vec![],
        }
    }

    fn oauth_token(refresh_token: Option<&str>) -> OAuthTokenPayload {
        OAuthTokenPayload {
            access_token: "new-access".into(),
            refresh_token: refresh_token.map(str::to_string),
            token_type: Some("Bearer".into()),
            scope: Some("mail".into()),
            expires_at: Some("2027-01-01T00:00:00Z".into()),
        }
    }

    fn oauth_identity(email: &str) -> OAuthIdentity {
        OAuthIdentity {
            email: email.into(),
            display_name: Some("OAuth User".into()),
        }
    }

    #[test]
    fn oauth_email_matching_preserves_provider_specific_identity_rules() {
        assert!(oauth_emails_match(
            OAuthProvider::Gmail,
            "sample.user@googlemail.com",
            "SampleUser@GMAIL.com",
        ));
        assert!(!oauth_emails_match(
            OAuthProvider::Outlook,
            "sample.user@outlook.com",
            "sampleuser@outlook.com",
        ));
    }

    #[tokio::test]
    async fn oauth_reconnect_replaces_the_client_without_replacing_the_account() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(
            &pool,
            "existing",
            "person@gmail.com",
            &oauth_config("old-client-refresh", "old-access"),
        )
        .await;

        let connection = AccountRepository::new(&pool)
            .connect_oauth(
                "existing",
                &oauth_client("desktop-client"),
                &oauth_token(Some("desktop-client-refresh")),
                &oauth_identity("person@gmail.com"),
                "2026-02-01",
            )
            .await
            .unwrap();
        assert_eq!(connection.account_id, "existing");
        let stored: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'existing'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stored.starts_with("enc:v2:"));
        let plain = decrypt_account_config("existing", &stored).unwrap();
        let oauth = oauth::load_stored_oauth(&plain).unwrap();
        assert_eq!(oauth.client_id.as_deref(), Some("desktop-client"));
        assert_eq!(
            oauth.refresh_token.as_deref(),
            Some("desktop-client-refresh")
        );
    }

    #[tokio::test]
    async fn oauth_update_encrypts_config_and_preserves_omitted_refresh_token() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(
            &pool,
            "existing",
            "person@gmail.com",
            &oauth_config("old-refresh", "old-access"),
        )
        .await;

        let connection = AccountRepository::new(&pool)
            .connect_oauth(
                "existing",
                &oauth_client("client"),
                &oauth_token(None),
                &oauth_identity("Person@Gmail.com"),
                "2026-02-01",
            )
            .await
            .unwrap();
        assert!(connection.has_refresh_token);

        let stored: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'existing'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stored.starts_with("enc:v2:"));
        assert!(!stored.contains("old-refresh"));
        let plain = decrypt_account_config("existing", &stored).unwrap();
        let oauth = oauth::load_stored_oauth(&plain).unwrap();
        assert_eq!(oauth.refresh_token.as_deref(), Some("old-refresh"));
        assert_eq!(oauth.access_token.as_deref(), Some("new-access"));
    }

    #[tokio::test]
    async fn the_account_list_carries_granted_scopes_and_dismissed_permissions() {
        use crate::utils::oauth::OAuthPurpose;
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(
            &pool,
            "existing",
            "person@gmail.com",
            &oauth_config("old-refresh", "old-access"),
        )
        .await;
        let repository = AccountRepository::new(&pool);
        let listed = repository.list_active().await.unwrap();
        assert_eq!(listed[0].oauth_granted_scopes, None);
        assert_eq!(listed[0].permission_hint_dismissed, "");

        let mut token = oauth_token(None);
        token.scope = Some("mail calendar".into());
        repository
            .connect_oauth(
                "existing",
                &oauth_client("client"),
                &token,
                &oauth_identity("person@gmail.com"),
                "2026-02-01",
            )
            .await
            .unwrap();
        repository
            .dismiss_permission_hint("existing", &[OAuthPurpose::Rules])
            .await
            .unwrap();
        repository
            .dismiss_permission_hint(
                "existing",
                &[OAuthPurpose::Rules, OAuthPurpose::ContactsWrite],
            )
            .await
            .unwrap();

        let listed = repository.list_active().await.unwrap();
        assert_eq!(
            listed[0].oauth_granted_scopes.as_deref(),
            Some("mail calendar")
        );
        assert_eq!(listed[0].permission_hint_dismissed, "rules contacts_write");
        assert!(matches!(
            repository.dismiss_permission_hint("missing", &[]).await,
            Err(AccountError::NotFound)
        ));
    }

    #[tokio::test]
    async fn oauth_matching_reuses_account_and_retires_empty_placeholder_atomically() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(&pool, "placeholder", "", "{}").await;
        insert_oauth_fixture(
            &pool,
            "existing",
            "person@gmail.com",
            &oauth_config("old-refresh", "old-access"),
        )
        .await;

        let connection = AccountRepository::new(&pool)
            .connect_oauth(
                "placeholder",
                &oauth_client("client"),
                &oauth_token(Some("new-refresh")),
                &oauth_identity("person@gmail.com"),
                "2026-02-01",
            )
            .await
            .unwrap();
        assert_eq!(connection.account_id, "existing");
        let active: i64 =
            sqlx::query_scalar("SELECT is_active FROM accounts WHERE id = 'placeholder'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(active, 0);
    }

    #[tokio::test]
    async fn oauth_placeholder_failure_rolls_back_existing_account_update() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(&pool, "placeholder", "", "{}").await;
        let original = oauth_config("old-refresh", "old-access");
        insert_oauth_fixture(&pool, "existing", "person@gmail.com", &original).await;
        sqlx::query(
            "CREATE TRIGGER fail_placeholder_retirement
             BEFORE UPDATE ON accounts
             WHEN OLD.id = 'placeholder'
             BEGIN SELECT RAISE(ABORT, 'retirement failed'); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let result = AccountRepository::new(&pool)
            .connect_oauth(
                "placeholder",
                &oauth_client("client"),
                &oauth_token(Some("new-refresh")),
                &oauth_identity("person@gmail.com"),
                "2026-02-01",
            )
            .await;
        assert!(matches!(result, Err(AccountError::Persistence(_))));
        let stored: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'existing'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            decrypt_account_config("existing", &stored)
                .unwrap()
                .as_str(),
            original
        );
    }

    #[tokio::test]
    async fn oauth_identity_mismatch_does_not_mutate_the_selected_account() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let original = oauth_config("old-refresh", "old-access");
        insert_oauth_fixture(&pool, "selected", "first@gmail.com", &original).await;

        let result = AccountRepository::new(&pool)
            .connect_oauth(
                "selected",
                &oauth_client("client"),
                &oauth_token(Some("new-refresh")),
                &oauth_identity("other@gmail.com"),
                "2026-02-01",
            )
            .await;
        assert!(matches!(result, Err(AccountError::OAuthIdentityMismatch)));
        let stored: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'selected'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            decrypt_account_config("selected", &stored)
                .unwrap()
                .as_str(),
            original
        );
    }

    #[tokio::test]
    async fn names_are_trimmed_validated_and_listed() {
        let pool = pool().await;
        insert_plain_account(&pool, "acc-a", DEFAULT_COLOR).await;
        let repository = AccountRepository::new(&pool);

        repository
            .set_names("acc-a", Some("  Work "), " Tom Example ")
            .await
            .expect("names");
        let listed = repository.list_active().await.expect("accounts");
        assert_eq!(listed[0].label.as_deref(), Some("Work"));
        assert_eq!(listed[0].display_name, "Tom Example");

        // A blank label falls back to the sender name instead of storing "".
        repository
            .set_names("acc-a", Some("   "), "Tom")
            .await
            .expect("cleared");
        assert_eq!(repository.list_active().await.unwrap()[0].label, None);

        for (label, sender) in [
            (Some("Work"), "Tom\r\nBcc: x@example.test"),
            (Some("Wo\u{7}rk"), "Tom"),
            (Some("x".repeat(MAX_ACCOUNT_NAME_CHARS + 1).as_str()), "Tom"),
        ] {
            assert!(matches!(
                repository.set_names("acc-a", label, sender).await,
                Err(AccountError::NameInvalid)
            ));
        }
        assert!(matches!(
            repository.set_names("missing", None, "Tom").await,
            Err(AccountError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_new_account_keeps_its_name_apart_from_the_sender() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        let repository = AccountRepository::new(&pool);
        let create = |label: Option<&str>, sender: &str, email: &str| CreateEmailAccount {
            display_name: sender.into(),
            label: label.map(Into::into),
            email: email.into(),
            provider: "imap".into(),
            config: None,
        };

        let named = repository
            .create_email(create(Some(" Work "), " Tom Example ", "a@example.test"))
            .await
            .expect("named account");
        assert_eq!(named.label.as_deref(), Some("Work"));
        assert_eq!(named.display_name, "Tom Example");
        let unnamed = repository
            .create_email(create(Some("  "), "Tom", "b@example.test"))
            .await
            .expect("unnamed account");
        assert_eq!(unnamed.label, None);
        assert!(matches!(
            repository
                .create_email(create(None, "Tom\r\nBcc: x@example.test", "c@example.test"))
                .await,
            Err(AccountError::NameInvalid)
        ));
    }

    #[tokio::test]
    async fn renewing_a_sign_in_keeps_the_edited_sender_name() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool().await;
        insert_oauth_fixture(
            &pool,
            "existing",
            "person@gmail.com",
            &oauth_config("old-refresh", "old-access"),
        )
        .await;
        insert_oauth_fixture(&pool, "fresh", "new@gmail.com", "{}").await;
        let repository = AccountRepository::new(&pool);

        for (id, email) in [("existing", "person@gmail.com"), ("fresh", "new@gmail.com")] {
            repository
                .connect_oauth(
                    id,
                    &oauth_client("client"),
                    &oauth_token(Some("new-refresh")),
                    &oauth_identity(email),
                    "2026-02-01",
                )
                .await
                .unwrap();
        }
        let name = |id: &'static str| {
            sqlx::query_scalar::<_, String>("SELECT display_name FROM accounts WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
        };
        assert_eq!(name("existing").await.unwrap(), "Existing");
        // The first connection still names the account after the profile.
        assert_eq!(name("fresh").await.unwrap(), "OAuth User");
    }

    #[test]
    fn a_stored_tls_false_is_reported_until_a_security_replaces_it() {
        use super::{config_with_security, stored_plaintext, AccountPlaintext, ConnectionSecurity};
        use crate::providers::security::MailSecurity;

        let imap = r#"{"imap":{"host":"127.0.0.1","password":"p","tls":false},
                       "smtp":{"host":"127.0.0.1","tls":false}}"#;
        // Refused on this machine too.
        assert_eq!(
            stored_plaintext("imap", imap),
            AccountPlaintext {
                incoming: true,
                smtp: true
            }
        );
        let pop3 = r#"{"pop3":{"host":"pop.example.test","password":"p","tls":false}}"#;
        assert!(stored_plaintext("pop3", pop3).incoming);
        assert!(!stored_plaintext("pop3", pop3).smtp);

        let chosen = config_with_security(
            "imap",
            imap,
            ConnectionSecurity {
                incoming: Some(MailSecurity::Starttls),
                smtp: None,
            },
        )
        .unwrap();
        assert_eq!(
            stored_plaintext("imap", &chosen),
            AccountPlaintext {
                incoming: false,
                smtp: true
            }
        );
    }

    #[test]
    fn security_is_set_where_each_provider_reads_it() {
        use MailSecurity::{Implicit, Starttls};
        let both = |incoming, smtp| ConnectionSecurity { incoming, smtp };

        // Flat IMAP: the incoming block is the root, SMTP keys are flat.
        let flat = r#"{"host":"h","password":"p","tls":false,"smtp_host":"s"}"#;
        let out: serde_json::Value = serde_json::from_str(
            &config_with_security("imap", flat, both(Some(Starttls), Some(Implicit))).unwrap(),
        )
        .unwrap();
        assert_eq!(out["security"], "starttls");
        assert_eq!(out["smtp_security"], "implicit");
        assert!(
            out.get("tls").is_none(),
            "a stated security replaces tls:false"
        );
        assert_eq!(out["password"], "p");

        // Nested IMAP with a root smtp block.
        let nested = r#"{"imap":{"host":"h","password":"p","security":"implicit"},"smtp":{"host":"s","tls":false}}"#;
        let out: serde_json::Value = serde_json::from_str(
            &config_with_security("imap", nested, both(None, Some(Starttls))).unwrap(),
        )
        .unwrap();
        assert!(out["imap"].get("security").is_none(), "None is automatic");
        assert_eq!(out["smtp"]["security"], "starttls");
        assert!(out["smtp"].get("tls").is_none());

        // POP3 without an SMTP block gets one only to hold a choice.
        let pop3 = r#"{"pop3":{"host":"h","password":"p"}}"#;
        let out: serde_json::Value = serde_json::from_str(
            &config_with_security("pop3", pop3, both(Some(Implicit), None)).unwrap(),
        )
        .unwrap();
        assert_eq!(out["pop3"]["security"], "implicit");
        assert!(out.get("smtp").is_none());
        let out: serde_json::Value = serde_json::from_str(
            &config_with_security("pop3", pop3, both(None, Some(Starttls))).unwrap(),
        )
        .unwrap();
        assert_eq!(out["smtp"]["security"], "starttls");

        // What was written reads back as stated.
        assert_eq!(stated_security("pop3", &out), both(None, Some(Starttls)));
    }
    #[test]
    fn a_stated_smtp_mode_clears_every_legacy_tls_the_provider_would_inherit() {
        let config = r#"{"imap":{"host":"h","password":"p","smtp_tls":false},"smtp":{"host":"s"}}"#;
        let out = config_with_security(
            "imap",
            config,
            ConnectionSecurity {
                incoming: None,
                smtp: Some(MailSecurity::Starttls),
            },
        )
        .unwrap();
        crate::providers::imap::ImapProvider::from_account_config(&out, "u")
            .expect("the merged config must resolve");
    }
    #[test]
    fn automatic_clears_an_explicit_mode_in_every_place_it_is_inherited_from() {
        let config = r#"{"imap":{"host":"h","password":"p","smtp_security":"implicit"},"smtp":{"host":"s","security":"implicit"}}"#;
        let stated: serde_json::Value = serde_json::from_str(config).unwrap();
        assert_eq!(
            stated_security("imap", &stated).smtp,
            Some(MailSecurity::Implicit)
        );
        let out = config_with_security(
            "imap",
            config,
            ConnectionSecurity {
                incoming: None,
                smtp: None,
            },
        )
        .unwrap();
        let out: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(stated_security("imap", &out).smtp, None);
        assert!(out["smtp"].get("security").is_none());
        assert!(out["imap"].get("smtp_security").is_none());
    }
}

/// The account's own address.
pub async fn primary_email<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT email FROM accounts WHERE id = ? LIMIT 1")
        .bind(account_id)
        .fetch_optional(executor)
        .await
}

/// An active account's stored (encrypted) configuration.
#[derive(Debug, FromRow)]
pub struct StoredAccountConfig {
    pub id: String,
    pub email: String,
    pub config: String,
}

/// The active account, or `RowNotFound`.
pub async fn active_account_config<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<StoredAccountConfig, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_as("SELECT id, email, config FROM accounts WHERE id = ? AND is_active = 1 LIMIT 1")
        .bind(account_id)
        .fetch_one(executor)
        .await
}

/// The active account `account_id` names, or every active one.
pub async fn active_account_configs<'e, E>(
    executor: E,
    account_id: Option<&str>,
) -> Result<Vec<StoredAccountConfig>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    match account_id {
        Some(account_id) => {
            sqlx::query_as("SELECT id, email, config FROM accounts WHERE id = ? AND is_active = 1")
                .bind(account_id)
                .fetch_all(executor)
                .await
        }
        None => {
            sqlx::query_as("SELECT id, email, config FROM accounts WHERE is_active = 1")
                .fetch_all(executor)
                .await
        }
    }
}

/// `(provider, email, stored config)` of an active IMAP or POP3 account.
pub async fn active_mail_account<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<Option<(String, String, String)>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT provider, email, config FROM accounts
         WHERE id = ? AND provider IN ('imap', 'pop3') AND is_active = 1",
    )
    .bind(account_id)
    .fetch_optional(executor)
    .await
}
