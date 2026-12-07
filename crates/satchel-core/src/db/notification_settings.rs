//! Notification policy beyond the global switch: per-subject overrides and VIP
//! senders.
//!
//! A subject is an account today; the table is keyed by an opaque id so other
//! sources (feeds) can reuse it. NULL columns inherit the global setting.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

/// Which mail may notify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyScope {
    All,
    Inbox,
    /// Only senders on the VIP list.
    Vip,
    Off,
}

impl NotifyScope {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "inbox" => Some(Self::Inbox),
            "vip" => Some(Self::Vip),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The global preferences a resolution starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalNotifyPrefs {
    pub enabled: bool,
    pub scope: NotifyScope,
    pub sound: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "core/db/notification_settings/")
)]
pub struct NotificationOverride {
    pub subject_id: String,
    /// `None` inherits the global switch; `Some(false)` mutes the subject.
    pub enabled: Option<bool>,
    /// "all" | "inbox" | "vip" | "off"; `None` inherits.
    pub scope: Option<String>,
    pub sound: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyVerdict {
    Notify {
        sound: bool,
    },
    /// `detail` follows the `setting_disabled` / `filter_*` reason's colon.
    Suppress {
        code: &'static str,
        detail: &'static str,
    },
}

pub const SETTING_DISABLED: &str = "setting_disabled";
pub const FILTER_NOT_VIP: &str = "filter_not_vip";

/// Decide one mail: global master, then the subject's override, then VIP.
///
/// The global switch and a global scope of `off` are the master: an override
/// can narrow or widen the scope but never turns notifications on again.
pub fn resolve(
    global: &GlobalNotifyPrefs,
    subject: Option<&NotificationOverride>,
    is_vip: bool,
) -> NotifyVerdict {
    if !global.enabled {
        return NotifyVerdict::Suppress {
            code: SETTING_DISABLED,
            detail: "notifications.enabled",
        };
    }
    if global.scope == NotifyScope::Off {
        return NotifyVerdict::Suppress {
            code: SETTING_DISABLED,
            detail: "notifications.scope=off",
        };
    }
    if subject.is_some_and(|s| s.enabled == Some(false)) {
        return NotifyVerdict::Suppress {
            code: SETTING_DISABLED,
            detail: "account.enabled",
        };
    }
    let scope = subject
        .and_then(|s| s.scope.as_deref())
        .and_then(NotifyScope::parse)
        .unwrap_or(global.scope);
    match scope {
        NotifyScope::Off => {
            return NotifyVerdict::Suppress {
                code: SETTING_DISABLED,
                detail: "account.scope=off",
            }
        }
        NotifyScope::Vip if !is_vip => {
            return NotifyVerdict::Suppress {
                code: FILTER_NOT_VIP,
                detail: "scope=vip",
            }
        }
        _ => {}
    }
    NotifyVerdict::Notify {
        sound: subject.and_then(|s| s.sound).unwrap_or(global.sound),
    }
}

pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// SQL predicate: the column holds a VIP address. The column must be a trusted
/// expression, never user input.
pub fn vip_sender_sql(address_column: &str) -> String {
    format!("LOWER(TRIM({address_column})) IN (SELECT sender_email FROM vip_senders)")
}

pub async fn load_override(
    pool: &SqlitePool,
    subject_id: &str,
) -> Result<Option<NotificationOverride>, sqlx::Error> {
    Ok(sqlx::query_as::<_, (String, Option<i64>, Option<String>, Option<i64>)>(
        "SELECT subject_id, enabled, scope, sound FROM notification_overrides WHERE subject_id = ?",
    )
    .bind(subject_id)
    .fetch_optional(pool)
    .await?
    .map(row))
}

pub async fn list_overrides(pool: &SqlitePool) -> Result<Vec<NotificationOverride>, sqlx::Error> {
    Ok(sqlx::query_as::<_, (String, Option<i64>, Option<String>, Option<i64>)>(
        "SELECT subject_id, enabled, scope, sound FROM notification_overrides ORDER BY subject_id",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(row)
    .collect())
}

fn row(
    (subject_id, enabled, scope, sound): (String, Option<i64>, Option<String>, Option<i64>),
) -> NotificationOverride {
    NotificationOverride {
        subject_id,
        enabled: enabled.map(|v| v != 0),
        scope,
        sound: sound.map(|v| v != 0),
    }
}

/// Store an override; one that inherits everything is removed instead.
/// An unknown scope is refused rather than stored.
pub async fn save_override(pool: &SqlitePool, value: &NotificationOverride) -> Result<(), String> {
    let subject = value.subject_id.trim();
    if subject.is_empty() {
        return Err("notification override subject must not be empty".into());
    }
    let scope = match value.scope.as_deref() {
        Some(raw) => Some(
            NotifyScope::parse(raw)
                .map(|_| raw.trim().to_ascii_lowercase())
                .ok_or_else(|| format!("unknown notification scope: {raw}"))?,
        ),
        None => None,
    };
    if value.enabled.is_none() && scope.is_none() && value.sound.is_none() {
        sqlx::query("DELETE FROM notification_overrides WHERE subject_id = ?")
            .bind(subject)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO notification_overrides (subject_id, enabled, scope, sound, updated_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(subject_id) DO UPDATE SET enabled = excluded.enabled,
           scope = excluded.scope, sound = excluded.sound, updated_at = excluded.updated_at",
    )
    .bind(subject)
    .bind(value.enabled)
    .bind(scope)
    .bind(value.sound)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn list_vips(pool: &SqlitePool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT sender_email FROM vip_senders ORDER BY sender_email")
        .fetch_all(pool)
        .await
}

pub async fn is_vip(pool: &SqlitePool, email: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vip_senders WHERE sender_email = ?)")
        .bind(normalize_email(email))
        .fetch_one(pool)
        .await
}

pub async fn set_vip(pool: &SqlitePool, email: &str, vip: bool) -> Result<(), String> {
    let email = normalize_email(email);
    if email.is_empty() || !email.contains('@') {
        return Err("vip sender address is invalid".into());
    }
    if vip {
        sqlx::query("INSERT OR IGNORE INTO vip_senders (sender_email, created_at) VALUES (?, ?)")
            .bind(email)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(pool)
            .await
    } else {
        sqlx::query("DELETE FROM vip_senders WHERE sender_email = ?")
            .bind(email)
            .execute(pool)
            .await
    }
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    fn global(enabled: bool, scope: NotifyScope, sound: bool) -> GlobalNotifyPrefs {
        GlobalNotifyPrefs {
            enabled,
            scope,
            sound,
        }
    }

    fn over(
        enabled: Option<bool>,
        scope: Option<&str>,
        sound: Option<bool>,
    ) -> NotificationOverride {
        NotificationOverride {
            subject_id: "a".into(),
            enabled,
            scope: scope.map(str::to_string),
            sound,
        }
    }

    fn suppressed(verdict: &NotifyVerdict) -> Option<&'static str> {
        match verdict {
            NotifyVerdict::Suppress { code, .. } => Some(code),
            NotifyVerdict::Notify { .. } => None,
        }
    }

    #[test]
    fn global_master_wins_over_any_override() {
        let always = over(Some(true), Some("all"), Some(true));
        for vip in [false, true] {
            assert_eq!(
                suppressed(&resolve(
                    &global(false, NotifyScope::Inbox, true),
                    Some(&always),
                    vip
                )),
                Some(SETTING_DISABLED)
            );
            assert_eq!(
                suppressed(&resolve(
                    &global(true, NotifyScope::Off, true),
                    Some(&always),
                    vip
                )),
                Some(SETTING_DISABLED)
            );
        }
    }

    #[test]
    fn no_override_inherits_the_global_settings() {
        let g = global(true, NotifyScope::Inbox, false);
        assert_eq!(
            resolve(&g, None, false),
            NotifyVerdict::Notify { sound: false }
        );
        let g = global(true, NotifyScope::Vip, true);
        assert_eq!(suppressed(&resolve(&g, None, false)), Some(FILTER_NOT_VIP));
        assert_eq!(
            resolve(&g, None, true),
            NotifyVerdict::Notify { sound: true }
        );
    }

    #[test]
    fn account_scope_matrix() {
        let g = global(true, NotifyScope::Inbox, true);
        // (account scope, is_vip) -> notifies
        for (scope, vip, expected) in [
            ("all", false, true),
            ("all", true, true),
            ("inbox", false, true),
            ("inbox", true, true),
            ("vip", false, false),
            ("vip", true, true),
            ("off", false, false),
            ("off", true, false),
        ] {
            let verdict = resolve(&g, Some(&over(None, Some(scope), None)), vip);
            assert_eq!(
                matches!(verdict, NotifyVerdict::Notify { .. }),
                expected,
                "{scope} vip={vip}"
            );
        }
    }

    #[test]
    fn muted_account_stays_muted_for_vips() {
        let g = global(true, NotifyScope::All, true);
        let muted = over(Some(false), None, None);
        assert_eq!(
            suppressed(&resolve(&g, Some(&muted), true)),
            Some(SETTING_DISABLED)
        );
    }

    #[test]
    fn account_widens_a_vip_only_default_and_overrides_sound() {
        let g = global(true, NotifyScope::Vip, true);
        let account = over(None, Some("inbox"), Some(false));
        assert_eq!(
            resolve(&g, Some(&account), false),
            NotifyVerdict::Notify { sound: false }
        );
    }

    #[test]
    fn unknown_stored_scope_falls_back_to_global() {
        let g = global(true, NotifyScope::Inbox, true);
        let odd = over(None, Some("bogus"), None);
        assert_eq!(
            resolve(&g, Some(&odd), false),
            NotifyVerdict::Notify { sound: true }
        );
    }

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn overrides_round_trip_and_inheriting_rows_disappear() {
        let pool = pool().await;
        save_override(&pool, &over(Some(false), Some("VIP"), Some(true)))
            .await
            .unwrap();
        let stored = load_override(&pool, "a").await.unwrap().unwrap();
        assert_eq!(stored, over(Some(false), Some("vip"), Some(true)));
        assert!(save_override(&pool, &over(None, Some("nonsense"), None))
            .await
            .is_err());
        save_override(&pool, &over(None, None, None)).await.unwrap();
        assert!(list_overrides(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn vip_list_is_case_insensitive_and_feeds_the_sql_predicate() {
        let pool = pool().await;
        set_vip(&pool, "  Boss@Example.COM ", true).await.unwrap();
        set_vip(&pool, "boss@example.com", true).await.unwrap();
        assert_eq!(list_vips(&pool).await.unwrap(), vec!["boss@example.com"]);
        assert!(is_vip(&pool, "BOSS@example.com").await.unwrap());
        let sql = format!("SELECT {}", vip_sender_sql("?"));
        let hit: bool = sqlx::query_scalar(&sql)
            .bind(" Boss@example.com")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(hit);
        assert!(set_vip(&pool, "not-an-address", true).await.is_err());
        set_vip(&pool, "boss@example.com", false).await.unwrap();
        assert!(!is_vip(&pool, "boss@example.com").await.unwrap());
    }
}
