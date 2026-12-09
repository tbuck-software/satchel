//! Durable OAuth authorization-flow state.
//!
//! The database is the sole authority for PKCE verifiers. Keeping a second
//! in-memory copy creates a race in which two callbacks can both spend the
//! same verifier even though the database row was consumed atomically.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, FromRow, Sqlite, SqlitePool, Transaction};
use thiserror::Error;

use crate::utils::{
    crypto,
    oauth::{OAuthGrantRequest, OAuthProvider, OAuthPurpose},
};

use super::accounts::{add_dismissed_permissions, OAuthAccountConnection};

/// An optional consent: what was put to the user and what they ticked. It rides
/// with the flow so the decision survives the process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionStep {
    pub offered: Vec<OAuthPurpose>,
    pub selected: Vec<OAuthPurpose>,
    /// The setup wizard asked and has not shown the outcome yet.
    pub wizard: bool,
}

#[derive(Clone)]
pub struct NewOAuthFlowSession {
    pub state: String,
    pub account_id: String,
    pub provider: String,
    pub code_verifier: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub redirect_uri: String,
    pub authorization_context: Option<OAuthGrantRequest>,
    /// The setup created `account_id` for this flow, so cleanup may deactivate it.
    pub created_account: bool,
    pub permission_step: Option<PermissionStep>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct OAuthFlowSession {
    pub account_id: String,
    pub provider: String,
    pub code_verifier: String,
    pub created_at: DateTime<Utc>,
    pub redirect_uri: Option<String>,
    pub authorization_context: Option<OAuthGrantRequest>,
}

/// How far an authorization flow got, as far as the database can tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OAuthFlowProgress {
    /// The verifier is unspent: the user is still at the provider.
    Authorizing,
    /// The verifier was spent, so a token exchange started.
    Exchanging,
    /// The flow ended for this message key.
    Failed(String),
    Completed(OAuthAccountConnection),
}

/// A flow seen without spending it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthFlowStatus {
    pub state: String,
    pub account_id: String,
    pub provider: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub created_account: bool,
    pub permission_step: Option<PermissionStep>,
    pub progress: OAuthFlowProgress,
}

/// Outcome rows are kept this long past their session expiry so a poll after a
/// restart still finds an answer instead of "unknown flow". A wizard step is
/// kept until it is finished, however long that takes.
const OUTCOME_RETENTION_HOURS: i64 = 24;
/// An exchange that was in flight when its flow expired gets this long to land.
const EXCHANGE_GRACE_MINUTES: i64 = 5;
const SUPERSEDED: &str = "backend.errors.oauthFlowSuperseded";
const TIMED_OUT: &str = "backend.errors.oauthCallbackTimedOut";

#[derive(FromRow)]
struct StoredOAuthFlowSession {
    account_id: String,
    provider: String,
    encrypted_code_verifier: String,
    created_at: String,
    expires_at: String,
    redirect_uri: Option<String>,
    authorization_context: Option<String>,
    created_account: bool,
    permission_step: Option<Json<PermissionStep>>,
}

#[derive(FromRow)]
struct StoredOAuthFlowStatus {
    state: String,
    account_id: String,
    provider: String,
    created_at: String,
    expires_at: String,
    error_key: Option<String>,
    completed_connection: Option<Json<OAuthAccountConnection>>,
    authorizing: bool,
    created_account: bool,
    permission_step: Option<Json<PermissionStep>>,
}

#[derive(Debug, Error)]
pub enum OAuthFlowError {
    #[error("oauth flow was not found or has expired")]
    NotFoundOrExpired,
    #[error("oauth flow credentials could not be accessed")]
    CredentialAccess { detail: String },
    #[error("oauth flow data is invalid")]
    InvalidSession { detail: String },
    #[error("oauth flow persistence failed")]
    Persistence(#[source] sqlx::Error),
}

impl From<sqlx::Error> for OAuthFlowError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(error)
    }
}

pub struct OAuthFlowRepository<'a> {
    pool: &'a SqlitePool,
}

impl<'a> OAuthFlowRepository<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    /// Prune expired flows and persist a fresh encrypted PKCE verifier as one
    /// transaction. A verifier is never written in plaintext.
    pub async fn create(&self, session: NewOAuthFlowSession) -> Result<(), OAuthFlowError> {
        let authorization_context = session
            .authorization_context
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| OAuthFlowError::InvalidSession {
                detail: error.to_string(),
            })?;
        let encrypted_code_verifier = crypto::encrypt_secret(
            &session.code_verifier,
            crypto::SecretContext::oauth_code_verifier(&session.state),
        )
        .map_err(|detail| OAuthFlowError::CredentialAccess { detail })?;
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        settle_expired(&mut transaction, session.created_at).await?;
        sqlx::query(
            "DELETE FROM oauth_flow_outcomes
             WHERE expires_at <= ? AND NOT COALESCE(json_extract(permission_step, '$.wizard'), 0)",
        )
        .bind((session.created_at - chrono::Duration::hours(OUTCOME_RETENTION_HOURS)).to_rfc3339())
        .execute(&mut *transaction)
        .await?;
        supersede_open_flows(&mut transaction, &session.account_id).await?;
        sqlx::query(
            "INSERT INTO oauth_flow_sessions
             (state, account_id, provider, encrypted_code_verifier, created_at, expires_at,
              redirect_uri, authorization_context, created_account, permission_step)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(session.state)
        .bind(session.account_id)
        .bind(session.provider)
        .bind(encrypted_code_verifier)
        .bind(session.created_at.to_rfc3339())
        .bind(session.expires_at.to_rfc3339())
        .bind(session.redirect_uri)
        .bind(authorization_context)
        .bind(session.created_account)
        .bind(session.permission_step.map(Json))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Atomically consume one non-expired verifier.
    ///
    /// The row is deleted before parsing or decryption, so corrupt data cannot
    /// be retried and concurrent callbacks cannot both receive the secret. The
    /// outcome row is written in the same transaction: without it a crash
    /// during the token exchange would leave no trace of the flow at all.
    pub async fn consume(
        &self,
        state: &str,
        now: DateTime<Utc>,
    ) -> Result<OAuthFlowSession, OAuthFlowError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let stored = sqlx::query_as::<_, StoredOAuthFlowSession>(
            "DELETE FROM oauth_flow_sessions
             WHERE state = ? AND expires_at > ?
             RETURNING account_id, provider, encrypted_code_verifier, created_at, expires_at,
                       redirect_uri, authorization_context, created_account, permission_step",
        )
        .bind(state)
        .bind(now.to_rfc3339())
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(OAuthFlowError::NotFoundOrExpired)?;
        sqlx::query(
            "INSERT INTO oauth_flow_outcomes
             (state, account_id, provider, created_at, expires_at, error_key, created_account,
              permission_step)
             VALUES (?, ?, ?, ?, ?, NULL, ?, ?)
             ON CONFLICT(state) DO NOTHING",
        )
        .bind(state)
        .bind(&stored.account_id)
        .bind(&stored.provider)
        .bind(&stored.created_at)
        .bind(&stored.expires_at)
        .bind(stored.created_account)
        .bind(&stored.permission_step)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let created_at = DateTime::parse_from_rfc3339(&stored.created_at)
            .map_err(|error| OAuthFlowError::InvalidSession {
                detail: error.to_string(),
            })?
            .with_timezone(&Utc);
        if !crypto::is_encrypted(&stored.encrypted_code_verifier) {
            return Err(OAuthFlowError::InvalidSession {
                detail: "stored PKCE verifier is not encrypted".to_string(),
            });
        }
        let code_verifier = crypto::decrypt_secret(
            &stored.encrypted_code_verifier,
            crypto::SecretContext::oauth_code_verifier(state),
        )
        .map_err(|detail| OAuthFlowError::CredentialAccess { detail })?;

        Ok(OAuthFlowSession {
            account_id: stored.account_id,
            provider: stored.provider,
            code_verifier,
            created_at,
            redirect_uri: stored.redirect_uri,
            authorization_context: stored
                .authorization_context
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|error| OAuthFlowError::InvalidSession {
                    detail: error.to_string(),
                })?,
        })
    }

    /// End an authorization that has not yet handed its verifier to an exchange.
    /// `refused`: the user said no, so what was offered counts as turned down.
    ///
    /// Like a successful callback, an answer after the flow expired changes
    /// nothing: the expiry already ended it as a timeout.
    pub async fn cancel_authorization(
        &self,
        state: &str,
        error_key: &str,
        refused: bool,
        now: DateTime<Utc>,
    ) -> Result<(), OAuthFlowError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let removed = sqlx::query_as::<_, StoredOAuthFlowSession>(
            "DELETE FROM oauth_flow_sessions WHERE state = ? AND expires_at > ?
             RETURNING account_id, provider, encrypted_code_verifier, created_at, expires_at,
                       redirect_uri, authorization_context, created_account, permission_step",
        )
        .bind(state)
        .bind(now.to_rfc3339())
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(removed) = removed {
            sqlx::query(
                "INSERT INTO oauth_flow_outcomes
                 (state, account_id, provider, created_at, expires_at, error_key, created_account,
                  permission_step)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(state)
            .bind(&removed.account_id)
            .bind(&removed.provider)
            .bind(&removed.created_at)
            .bind(&removed.expires_at)
            .bind(error_key)
            .bind(removed.created_account)
            .bind(&removed.permission_step)
            .execute(&mut *transaction)
            .await?;
            if let Some(Json(step)) = removed.permission_step.filter(|_| refused) {
                add_dismissed_permissions(&mut transaction, &removed.account_id, &step.offered)
                    .await?;
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Record a failure after this caller spent the verifier.
    pub async fn fail_exchange(&self, state: &str, error_key: &str) -> Result<(), OAuthFlowError> {
        sqlx::query(
            "UPDATE oauth_flow_outcomes SET error_key = ?
             WHERE state = ? AND error_key IS NULL AND completed_connection IS NULL",
        )
        .bind(error_key)
        .bind(state)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Read both halves in one SQLite snapshot while a callback may consume the verifier.
    pub async fn status(
        &self,
        state: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<OAuthFlowStatus>, OAuthFlowError> {
        let read = || {
            sqlx::query_as::<_, StoredOAuthFlowStatus>(
                "SELECT state, account_id, provider, created_at, expires_at, NULL AS error_key,
                        NULL AS completed_connection, 1 AS authorizing, created_account,
                        permission_step
                 FROM oauth_flow_sessions WHERE state = ? AND expires_at > ?
                 UNION ALL
                 SELECT state, account_id, provider, created_at, expires_at, error_key,
                        completed_connection, 0, created_account, permission_step
                 FROM oauth_flow_outcomes WHERE state = ?",
            )
            .bind(state)
            .bind(now.to_rfc3339())
            .bind(state)
            .fetch_optional(self.pool)
        };
        let mut row = read().await?;
        if row.is_none() && self.settle_expired(now).await? {
            row = read().await?;
        }
        row.map(decode_status).transpose()
    }

    /// Turn what expired into outcomes. Returns whether anything was due, so a
    /// poll for an unknown state costs one read.
    async fn settle_expired(&self, now: DateTime<Utc>) -> Result<bool, OAuthFlowError> {
        let due: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM oauth_flow_sessions WHERE expires_at <= ?1)
                 OR EXISTS ({UNFINISHED_WIZARD_EXCHANGE})"
        ))
        .bind(now.to_rfc3339())
        .bind(exchange_cutoff(now))
        .fetch_one(self.pool)
        .await?;
        if due {
            let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            settle_expired(&mut transaction, now).await?;
            transaction.commit().await?;
        }
        Ok(due)
    }

    /// Every flow a restarted app could still finish, newest first.
    pub async fn open_flows(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<OAuthFlowStatus>, OAuthFlowError> {
        let now = now.to_rfc3339();
        sqlx::query_as::<_, StoredOAuthFlowStatus>(
            "SELECT state, account_id, provider, created_at, expires_at, NULL AS error_key,
                    NULL AS completed_connection, 1 AS authorizing, created_account, permission_step
             FROM oauth_flow_sessions WHERE expires_at > ?
             UNION ALL
             SELECT state, account_id, provider, created_at, expires_at, error_key,
                    completed_connection, 0, created_account, permission_step
             FROM oauth_flow_outcomes
             WHERE error_key IS NULL AND completed_connection IS NULL AND expires_at > ?
             ORDER BY created_at DESC",
        )
        .bind(&now)
        .bind(&now)
        .fetch_all(self.pool)
        .await?
        .into_iter()
        .map(decode_status)
        .collect()
    }

    /// The newest optional consent of the setup wizard whose outcome it has not
    /// shown: still at the provider, or finished while the app was gone. It stays
    /// until `finish_permission_step`; only the verifier expires, and an expired
    /// attempt comes back as a retryable timeout.
    pub async fn pending_permission_step(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<OAuthFlowStatus>, OAuthFlowError> {
        self.settle_expired(now).await?;
        sqlx::query_as::<_, StoredOAuthFlowStatus>(
            "SELECT flow.* FROM (
               SELECT state, account_id, provider, created_at, expires_at, NULL AS error_key,
                      NULL AS completed_connection, 1 AS authorizing, created_account,
                      permission_step
               FROM oauth_flow_sessions WHERE expires_at > ?
               UNION ALL
               SELECT state, account_id, provider, created_at, expires_at, error_key,
                      completed_connection, 0, created_account, permission_step
               FROM oauth_flow_outcomes
             ) AS flow
             JOIN accounts ON accounts.id = flow.account_id AND accounts.is_active = 1
             WHERE json_extract(flow.permission_step, '$.wizard')
             ORDER BY flow.created_at DESC LIMIT 1",
        )
        .bind(now.to_rfc3339())
        .fetch_optional(self.pool)
        .await?
        .map(decode_status)
        .transpose()
    }

    /// The wizard has shown this step's outcome; it is not recovered again.
    pub async fn finish_permission_step(
        &self,
        account_id: &str,
        state: &str,
    ) -> Result<(), OAuthFlowError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        for table in ["oauth_flow_sessions", "oauth_flow_outcomes"] {
            sqlx::query(&format!(
                "UPDATE {table} SET permission_step =
                   json_set(permission_step, '$.wizard', json('false'))
                 WHERE state = ? AND account_id = ? AND permission_step IS NOT NULL"
            ))
            .bind(state)
            .bind(account_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

/// Exchanges that never finished, for a wizard step: the process died after the
/// verifier was spent.
const UNFINISHED_WIZARD_EXCHANGE: &str = "SELECT 1 FROM oauth_flow_outcomes
     WHERE error_key IS NULL AND completed_connection IS NULL AND expires_at <= ?2
       AND json_extract(permission_step, '$.wizard')";

fn exchange_cutoff(now: DateTime<Utc>) -> String {
    (now - chrono::Duration::minutes(EXCHANGE_GRACE_MINUTES)).to_rfc3339()
}

/// The verifier of an expired flow is gone for good. A wizard step keeps its
/// decision: it becomes a failed outcome the user can retry.
async fn settle_expired(
    transaction: &mut Transaction<'_, Sqlite>,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let now_text = now.to_rfc3339();
    sqlx::query(
        "INSERT INTO oauth_flow_outcomes
         (state, account_id, provider, created_at, expires_at, error_key, created_account,
          permission_step)
         SELECT state, account_id, provider, created_at, expires_at, ?, created_account,
                permission_step
         FROM oauth_flow_sessions
         WHERE expires_at <= ? AND json_extract(permission_step, '$.wizard')
         ON CONFLICT(state) DO NOTHING",
    )
    .bind(TIMED_OUT)
    .bind(&now_text)
    .execute(&mut **transaction)
    .await?;
    sqlx::query("DELETE FROM oauth_flow_sessions WHERE expires_at <= ?")
        .bind(&now_text)
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "UPDATE oauth_flow_outcomes SET error_key = ?
         WHERE error_key IS NULL AND completed_connection IS NULL AND expires_at <= ?
           AND json_extract(permission_step, '$.wizard')",
    )
    .bind(TIMED_OUT)
    .bind(exchange_cutoff(now))
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// A newer attempt for an account replaces the open ones: their verifiers go,
/// and one already spent can no longer commit (`flow_is_open`).
async fn supersede_open_flows(
    transaction: &mut Transaction<'_, Sqlite>,
    account_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO oauth_flow_outcomes
         (state, account_id, provider, created_at, expires_at, error_key, created_account)
         SELECT state, account_id, provider, created_at, expires_at, ?, created_account
         FROM oauth_flow_sessions WHERE account_id = ?
         ON CONFLICT(state) DO NOTHING",
    )
    .bind(SUPERSEDED)
    .bind(account_id)
    .execute(&mut **transaction)
    .await?;
    sqlx::query("DELETE FROM oauth_flow_sessions WHERE account_id = ?")
        .bind(account_id)
        .execute(&mut **transaction)
        .await?;
    sqlx::query(
        "UPDATE oauth_flow_outcomes SET error_key = ?, permission_step = NULL
         WHERE account_id = ? AND error_key IS NULL AND completed_connection IS NULL",
    )
    .bind(SUPERSEDED)
    .bind(account_id)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Whether this exchange is still the account's current attempt. A flow that
/// was superseded or timed out has an error on record and may change nothing.
pub(super) async fn flow_is_open(
    transaction: &mut Transaction<'_, Sqlite>,
    state: &str,
    account_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM oauth_flow_outcomes
         WHERE state = ? AND account_id = ? AND error_key IS NULL AND completed_connection IS NULL)",
    )
    .bind(state)
    .bind(account_id)
    .fetch_one(&mut **transaction)
    .await
}

pub(super) async fn complete_exchange(
    transaction: &mut Transaction<'_, Sqlite>,
    state: &str,
    session_account_id: &str,
    connection: &OAuthAccountConnection,
) -> Result<(), sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE oauth_flow_outcomes SET completed_connection = ?
         WHERE state = ? AND account_id = ? AND error_key IS NULL AND completed_connection IS NULL",
    )
    .bind(Json(connection))
    .bind(state)
    .bind(session_account_id)
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    let step: Option<Json<PermissionStep>> =
        sqlx::query_scalar("SELECT permission_step FROM oauth_flow_outcomes WHERE state = ?")
            .bind(state)
            .fetch_one(&mut **transaction)
            .await?;
    if let (Some(Json(step)), Ok(provider)) = (step, OAuthProvider::parse(&connection.provider)) {
        // Whatever was offered and not granted was turned down.
        let granted = connection.granted_scopes.as_deref().unwrap_or_default();
        let declined: Vec<OAuthPurpose> = step
            .offered
            .into_iter()
            .filter(|purpose| !purpose.granted_by(provider, granted))
            .collect();
        add_dismissed_permissions(transaction, &connection.account_id, &declined).await?;
    }
    Ok(())
}

fn decode_status(stored: StoredOAuthFlowStatus) -> Result<OAuthFlowStatus, OAuthFlowError> {
    let progress = match (
        stored.authorizing,
        stored.error_key,
        stored.completed_connection,
    ) {
        (true, _, _) => OAuthFlowProgress::Authorizing,
        (_, Some(error), _) => OAuthFlowProgress::Failed(error),
        (_, _, Some(Json(connection))) => OAuthFlowProgress::Completed(connection),
        _ => OAuthFlowProgress::Exchanging,
    };
    Ok(OAuthFlowStatus {
        state: stored.state,
        account_id: stored.account_id,
        provider: stored.provider,
        created_at: parse_timestamp(&stored.created_at)?,
        expires_at: parse_timestamp(&stored.expires_at)?,
        created_account: stored.created_account,
        permission_step: stored.permission_step.map(|Json(step)| step),
        progress,
    })
}

fn parse_timestamp(value: &str) -> Result<DateTime<Utc>, OAuthFlowError> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|error| OAuthFlowError::InvalidSession {
            detail: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool(max_connections: u32) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .connect("sqlite::memory:")
            .await
            .expect("memory db");
        crate::db::init(&pool).await.expect("migrations");
        pool
    }

    async fn account(pool: &SqlitePool) {
        account_named(pool, "account").await;
    }

    async fn account_named(pool: &SqlitePool, id: &str) {
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, sync_state,
              color, is_active, created_at, updated_at)
             VALUES (?, 'Account', '', 'gmail', '{}', '', '{}', '#000000', 1, ?, ?)",
        )
        .bind(id)
        .bind(Utc::now().to_rfc3339())
        .bind(Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
    }

    fn new_session(now: DateTime<Utc>) -> NewOAuthFlowSession {
        NewOAuthFlowSession {
            state: "state".into(),
            account_id: "account".into(),
            provider: "gmail".into(),
            code_verifier: "pkce-secret".into(),
            created_at: now,
            expires_at: now + chrono::Duration::minutes(15),
            redirect_uri: "http://127.0.0.1:1234/oauth/callback".into(),
            created_account: false,
            permission_step: None,
            authorization_context: Some(OAuthGrantRequest {
                purpose: crate::utils::oauth::OAuthPurpose::Calendar,
                optional: Vec::new(),
                scopes: vec![
                    crate::utils::oauth::GOOGLE_MAIL_SCOPE.into(),
                    crate::utils::oauth::GOOGLE_CALENDAR_SCOPE.into(),
                ],
            }),
        }
    }

    #[tokio::test]
    async fn create_encrypts_verifier_and_survives_repository_restart() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();

        let stored: String = sqlx::query_scalar(
            "SELECT encrypted_code_verifier FROM oauth_flow_sessions WHERE state = 'state'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(stored.starts_with("enc:v2:"));
        assert!(!stored.contains("pkce-secret"));

        let restarted_repository = OAuthFlowRepository::new(&pool);
        let consumed = restarted_repository.consume("state", now).await.unwrap();
        assert_eq!(consumed.code_verifier, "pkce-secret");
        assert_eq!(
            consumed.authorization_context,
            new_session(now).authorization_context
        );
        assert_eq!(
            consumed.redirect_uri.as_deref(),
            Some("http://127.0.0.1:1234/oauth/callback")
        );
    }

    #[tokio::test]
    async fn create_prunes_expired_sessions_and_consume_rejects_expiry() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let mut expired = new_session(now - chrono::Duration::hours(1));
        expired.state = "expired".into();
        OAuthFlowRepository::new(&pool)
            .create(expired)
            .await
            .unwrap();
        assert!(matches!(
            OAuthFlowRepository::new(&pool)
                .consume("expired", now)
                .await,
            Err(OAuthFlowError::NotFoundOrExpired)
        ));

        let mut fresh = new_session(now);
        fresh.state = "fresh".into();
        OAuthFlowRepository::new(&pool).create(fresh).await.unwrap();
        let expired_count: i64 =
            sqlx::query_scalar("SELECT COUNT(1) FROM oauth_flow_sessions WHERE state = 'expired'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(expired_count, 0);
    }

    #[tokio::test]
    async fn concurrent_callbacks_can_consume_a_verifier_only_once() {
        crate::utils::crypto::seed_master_key_for_tests();
        // A shared-cache URI is needed for multiple SQLite connections.
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite:file:oauth-consume?mode=memory&cache=shared")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();

        let left_repository = OAuthFlowRepository::new(&pool);
        let right_repository = OAuthFlowRepository::new(&pool);
        let (left, right) = tokio::join!(
            left_repository.consume("state", now),
            right_repository.consume("state", now),
        );
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
    }

    #[tokio::test]
    async fn corrupt_verifier_is_consumed_before_decryption_fails() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();
        sqlx::query(
            "UPDATE oauth_flow_sessions SET encrypted_code_verifier = 'enc:v1:broken' WHERE state = 'state'",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(matches!(
            OAuthFlowRepository::new(&pool).consume("state", now).await,
            Err(OAuthFlowError::CredentialAccess { .. })
        ));
        assert!(matches!(
            OAuthFlowRepository::new(&pool).consume("state", now).await,
            Err(OAuthFlowError::NotFoundOrExpired)
        ));
    }

    #[tokio::test]
    async fn plaintext_verifier_is_rejected_and_consumed_without_being_returned() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();
        sqlx::query(
            "UPDATE oauth_flow_sessions
             SET encrypted_code_verifier = 'legacy-plaintext-verifier'
             WHERE state = 'state'",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(matches!(
            OAuthFlowRepository::new(&pool).consume("state", now).await,
            Err(OAuthFlowError::InvalidSession { .. })
        ));
        assert!(matches!(
            OAuthFlowRepository::new(&pool).consume("state", now).await,
            Err(OAuthFlowError::NotFoundOrExpired)
        ));
    }
    #[tokio::test]
    async fn status_reads_a_live_session_without_spending_it() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();

        let status = OAuthFlowRepository::new(&pool)
            .status("state", now)
            .await
            .unwrap()
            .expect("open flow");
        assert_eq!(status.progress, OAuthFlowProgress::Authorizing);
        assert_eq!(status.account_id, "account");

        // The reading method must not have touched the verifier.
        let session = OAuthFlowRepository::new(&pool)
            .consume("state", now)
            .await
            .unwrap();
        assert_eq!(session.code_verifier, "pkce-secret");
    }

    #[tokio::test]
    async fn an_expired_session_is_no_longer_reported() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();

        let later = now + chrono::Duration::minutes(16);
        assert!(OAuthFlowRepository::new(&pool)
            .status("state", later)
            .await
            .unwrap()
            .is_none());
        assert!(OAuthFlowRepository::new(&pool)
            .open_flows(later)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_consumed_session_stays_visible_as_an_exchange_in_progress() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        OAuthFlowRepository::new(&pool)
            .create(new_session(now))
            .await
            .unwrap();
        OAuthFlowRepository::new(&pool)
            .consume("state", now)
            .await
            .unwrap();

        let status = OAuthFlowRepository::new(&pool)
            .status("state", now)
            .await
            .unwrap()
            .expect("outcome row");
        assert_eq!(status.progress, OAuthFlowProgress::Exchanging);
        assert_eq!(status.created_at, now);
    }

    #[tokio::test]
    async fn a_failure_key_outlives_the_verifier_in_both_orders() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);

        repository.create(new_session(now)).await.unwrap();
        repository
            .cancel_authorization("state", "backend.errors.a", false, now)
            .await
            .unwrap();
        assert_eq!(
            repository
                .status("state", now)
                .await
                .unwrap()
                .unwrap()
                .progress,
            OAuthFlowProgress::Failed("backend.errors.a".into())
        );
        // The verifier is gone with it: a late callback cannot revive the flow.
        assert!(matches!(
            repository.consume("state", now).await,
            Err(OAuthFlowError::NotFoundOrExpired)
        ));

        let mut second = new_session(now);
        second.state = "second".into();
        repository.create(second).await.unwrap();
        repository.consume("second", now).await.unwrap();
        repository
            .fail_exchange("second", "backend.errors.b")
            .await
            .unwrap();
        assert_eq!(
            repository
                .status("second", now)
                .await
                .unwrap()
                .unwrap()
                .progress,
            OAuthFlowProgress::Failed("backend.errors.b".into())
        );
    }

    #[tokio::test]
    async fn a_finished_flow_is_no_longer_offered_for_resuming() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository.create(new_session(now)).await.unwrap();
        repository.consume("state", now).await.unwrap();
        let connection = OAuthAccountConnection {
            account_id: "account".into(),
            provider: "gmail".into(),
            has_refresh_token: true,
            expires_at: None,
            granted_scopes: None,
        };
        let mut tx = pool.begin().await.unwrap();
        complete_exchange(&mut tx, "state", "account", &connection)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            repository
                .status("state", now)
                .await
                .unwrap()
                .unwrap()
                .progress,
            OAuthFlowProgress::Completed(connection),
        );
        assert!(repository.open_flows(now).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn open_flows_lists_what_a_restart_could_still_finish() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);

        account_named(&pool, "second").await;
        account_named(&pool, "third").await;
        repository.create(new_session(now)).await.unwrap();
        let mut exchanging = new_session(now + chrono::Duration::seconds(1));
        exchanging.state = "exchanging".into();
        exchanging.account_id = "second".into();
        repository.create(exchanging).await.unwrap();
        repository.consume("exchanging", now).await.unwrap();
        let mut failed = new_session(now + chrono::Duration::seconds(2));
        failed.state = "failed".into();
        failed.account_id = "third".into();
        repository.create(failed).await.unwrap();
        repository
            .cancel_authorization("failed", "backend.errors.a", false, now)
            .await
            .unwrap();

        let open = repository.open_flows(now).await.unwrap();
        let states: Vec<&str> = open.iter().map(|flow| flow.state.as_str()).collect();
        assert_eq!(states, vec!["exchanging", "state"]);
    }

    #[tokio::test]
    async fn outcome_rows_are_pruned_once_they_are_long_past_use() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository.create(new_session(now)).await.unwrap();
        repository.consume("state", now).await.unwrap();

        let mut later = new_session(now + chrono::Duration::hours(25));
        later.state = "later".into();
        later.expires_at = now + chrono::Duration::hours(25) + chrono::Duration::minutes(15);
        repository.create(later).await.unwrap();

        assert!(repository.status("state", now).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_flow_remembers_whether_its_account_was_created_by_the_setup() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let repository = OAuthFlowRepository::new(&pool);
        let now = Utc::now();
        repository
            .create(NewOAuthFlowSession {
                created_account: true,
                ..new_session(now)
            })
            .await
            .unwrap();
        let flows = repository.open_flows(now).await.unwrap();
        assert!(flows[0].created_account);

        // The marker survives the verifier being spent, and a cancellation.
        repository.consume("state", now).await.unwrap();
        let flows = repository.open_flows(now).await.unwrap();
        assert!(flows[0].created_account);
        assert!(!repository
            .status("missing", now)
            .await
            .unwrap()
            .is_some_and(|status| status.created_account));
    }

    fn wizard_session(state: &str, now: DateTime<Utc>) -> NewOAuthFlowSession {
        NewOAuthFlowSession {
            state: state.into(),
            permission_step: Some(PermissionStep {
                offered: vec![OAuthPurpose::Calendar, OAuthPurpose::Rules],
                selected: vec![OAuthPurpose::Calendar],
                wizard: true,
            }),
            ..new_session(now)
        }
    }

    async fn dismissed(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT permission_hint_dismissed FROM accounts WHERE id = 'account'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_retry_supersedes_an_open_attempt_in_both_of_its_states() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository
            .create(wizard_session("waiting", now))
            .await
            .unwrap();
        repository
            .create(wizard_session("exchanging", now))
            .await
            .unwrap();
        // Creating the second one already replaced the first.
        repository.consume("exchanging", now).await.unwrap();
        repository
            .create(wizard_session("retry", now))
            .await
            .unwrap();

        for state in ["waiting", "exchanging"] {
            assert!(matches!(
                repository.consume(state, now).await,
                Err(OAuthFlowError::NotFoundOrExpired)
            ));
            let status = repository.status(state, now).await.unwrap().unwrap();
            assert_eq!(
                status.progress,
                OAuthFlowProgress::Failed(SUPERSEDED.into())
            );
            // Only the current attempt is the wizard's step.
            assert_eq!(status.permission_step, None);
        }
        let mut transaction = pool.begin().await.unwrap();
        assert!(!flow_is_open(&mut transaction, "exchanging", "account")
            .await
            .unwrap());
        drop(transaction);
        assert_eq!(
            repository
                .pending_permission_step(now)
                .await
                .unwrap()
                .unwrap()
                .state,
            "retry"
        );
        // Another account's attempts are not touched.
        account_named(&pool, "other").await;
        let mut other = wizard_session("other-flow", now);
        other.account_id = "other".into();
        repository.create(other).await.unwrap();
        assert!(repository
            .status("retry", now)
            .await
            .unwrap()
            .is_some_and(|status| status.progress == OAuthFlowProgress::Authorizing));
    }

    #[tokio::test]
    async fn a_wizard_step_outlives_its_verifier_until_it_is_finished() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository
            .create(wizard_session("step", now))
            .await
            .unwrap();
        let mut plain = new_session(now);
        plain.state = "plain".into();
        plain.account_id = "plain-account".into();
        account_named(&pool, "plain-account").await;
        repository.create(plain).await.unwrap();

        let later = now + chrono::Duration::days(3);
        // The verifier expired on schedule.
        assert!(matches!(
            repository.consume("step", later).await,
            Err(OAuthFlowError::NotFoundOrExpired)
        ));
        let step = repository
            .pending_permission_step(later)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.progress, OAuthFlowProgress::Failed(TIMED_OUT.into()));
        assert_eq!(
            step.permission_step.map(|step| step.selected),
            Some(vec![OAuthPurpose::Calendar])
        );
        // A flow without a step leaves nothing behind.
        assert!(repository.status("plain", later).await.unwrap().is_none());

        // Neither a later start nor the retention sweeps it.
        account_named(&pool, "next").await;
        let mut next = new_session(later);
        next.state = "next".into();
        next.account_id = "next".into();
        repository.create(next).await.unwrap();
        assert!(repository
            .pending_permission_step(later)
            .await
            .unwrap()
            .is_some());

        // Finishing names the flow: another state does not clear it.
        repository
            .finish_permission_step("account", "other-state")
            .await
            .unwrap();
        assert!(repository
            .pending_permission_step(later)
            .await
            .unwrap()
            .is_some());
        repository
            .finish_permission_step("account", "step")
            .await
            .unwrap();
        assert!(repository
            .pending_permission_step(later)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn an_exchange_that_never_finished_is_a_timeout_the_wizard_can_retry() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository
            .create(wizard_session("step", now))
            .await
            .unwrap();
        repository.consume("step", now).await.unwrap();

        // Still inside the exchange grace period right after expiry.
        let just_after = now + chrono::Duration::minutes(16);
        let step = repository
            .pending_permission_step(just_after)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.progress, OAuthFlowProgress::Exchanging);
        let later = now + chrono::Duration::hours(1);
        let step = repository
            .pending_permission_step(later)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.progress, OAuthFlowProgress::Failed(TIMED_OUT.into()));
    }

    #[tokio::test]
    async fn a_denial_after_the_flow_expired_turns_nothing_down() {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = pool(1).await;
        account(&pool).await;
        let now = Utc::now();
        let repository = OAuthFlowRepository::new(&pool);
        repository
            .create(wizard_session("late", now))
            .await
            .unwrap();
        let after = now + chrono::Duration::minutes(20);
        repository
            .cancel_authorization(
                "late",
                "backend.errors.oauthAuthorizationCancelled",
                true,
                after,
            )
            .await
            .unwrap();
        assert_eq!(dismissed(&pool).await, "");
        let step = repository
            .pending_permission_step(after)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.progress, OAuthFlowProgress::Failed(TIMED_OUT.into()));

        repository
            .create(wizard_session("in-time", after))
            .await
            .unwrap();
        repository
            .cancel_authorization(
                "in-time",
                "backend.errors.oauthAuthorizationCancelled",
                true,
                after,
            )
            .await
            .unwrap();
        assert_eq!(dismissed(&pool).await, "calendar rules");
    }
}
