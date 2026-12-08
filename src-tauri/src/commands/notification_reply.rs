//! Quick reply typed into a mail notification (macOS `UNTextInputNotificationAction`).
//!
//! The reply goes through `send_message_inner` in composer mode, so it is
//! queued in the outbox with the undo-send window and the identity's
//! signature like any other send. It is never sent directly. Whatever the
//! banner cannot decide for the user (a chat, a mailing-list or unresolved
//! reply target) is handed to the app with the typed text instead.

// Only the macOS delegate calls this; Linux builds it for the tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use sqlx::SqlitePool;
use tauri::AppHandle;

use crate::commands::messages::{
    parse_address_json, send_message_inner, OutgoingMessageInput, SendMode,
};

/// The notification a reply answers: the thread and account it displayed.
#[derive(Debug, Clone)]
pub(crate) struct ReplyBinding {
    pub message_id: String,
    pub thread_id: String,
    /// Absent on banners delivered before the account travelled in `userInfo`.
    pub account_id: Option<String>,
}

#[derive(Debug)]
pub(crate) enum ReplyPlan {
    Send {
        account_id: String,
        input: Box<OutgoingMessageInput>,
    },
    /// Not sendable from a banner; the app opens with the text.
    OpenApp {
        thread_id: String,
        text: String,
        chat: bool,
    },
}

#[derive(Debug, PartialEq)]
pub(crate) enum ReplyOutcome {
    Queued {
        thread_id: String,
    },
    OpenApp {
        thread_id: String,
        text: String,
        chat: bool,
    },
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    account_id: String,
    thread_id: Option<String>,
    subject: Option<String>,
    from_address: String,
    reply_to: Option<String>,
    is_list: bool,
}

/// Every address the user owns, across all accounts and aliases.
async fn own_addresses(pool: &SqlitePool) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT LOWER(TRIM(email)) FROM accounts
         UNION SELECT LOWER(TRIM(email)) FROM account_aliases",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load own addresses: {error}"))
}

/// The composer's default reply target (`preferredExternalReplyAddress`):
/// Reply-To, else From, skipping anything the user owns.
fn pick_target(reply_to: Option<&str>, from: &str, own: &[String]) -> Option<(String, bool)> {
    let owned = |address: &str| own.iter().any(|o| o == &address.trim().to_lowercase());
    [(reply_to.unwrap_or(""), true), (from, false)]
        .into_iter()
        .map(|(address, from_reply_to)| (address.trim(), from_reply_to))
        .find(|(address, _)| !address.is_empty() && !owned(address))
        .map(|(address, from_reply_to)| (address.to_string(), from_reply_to))
}

pub(crate) async fn plan_reply(
    pool: &SqlitePool,
    binding: &ReplyBinding,
    text: &str,
    empty_subject: &str,
) -> Result<ReplyPlan, String> {
    let body = text.trim().to_string();
    if body.is_empty() {
        return Err("reply is empty".into());
    }
    let row = sqlx::query_as::<_, TargetRow>(
        "SELECT account_id, thread_id, subject, from_address, reply_to,
                (COALESCE(list_unsubscribe, '') <> ''
                 OR LOWER(COALESCE(raw_headers, '')) LIKE '%' || char(10) || 'list-id:%'
                 OR LOWER(COALESCE(raw_headers, '')) LIKE 'list-id:%') AS is_list
         FROM messages WHERE id = ? LIMIT 1",
    )
    .bind(&binding.message_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load reply target: {error}"))?
    .ok_or_else(|| "reply target message is gone".to_string())?;
    let thread_id = row.thread_id.clone().unwrap_or_default();
    // The banner names message, thread and account; all three must still agree.
    if thread_id != binding.thread_id
        || binding
            .account_id
            .as_deref()
            .is_some_and(|account| account != row.account_id)
    {
        return Err("notification does not match its message".into());
    }
    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM accounts WHERE id = ?")
        .bind(&row.account_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load account kind: {error}"))?;
    if kind.as_deref() != Some("email") {
        return Err("only email accounts can be replied to".into());
    }

    let open_app = |chat: bool| ReplyPlan::OpenApp {
        thread_id: thread_id.clone(),
        text: body.clone(),
        chat,
    };
    // A chat reply needs the recipient, encryption and signing checks, and
    // possibly a confirmation; the banner shows none of them.
    let mut conn = pool
        .acquire()
        .await
        .map_err(|error| format!("reply connection: {error}"))?;
    if satchel_core::db::chats::holds_chat(&mut conn, &thread_id)
        .await
        .map_err(|error| format!("chat lookup: {error}"))?
    {
        return Ok(open_app(true));
    }
    drop(conn);

    let own = own_addresses(pool).await?;
    let reply_to = parse_address_json(row.reply_to).into_iter().next();
    let Some((target, from_reply_to)) = pick_target(reply_to.as_deref(), &row.from_address, &own)
    else {
        return Ok(open_app(false));
    };
    // A list's Reply-To sends to everyone on it: the user has to see that.
    if from_reply_to && row.is_list {
        return Ok(open_app(false));
    }

    Ok(ReplyPlan::Send {
        account_id: row.account_id,
        input: Box::new(OutgoingMessageInput {
            to: vec![target],
            subject: crate::email::subject::reply_subject(
                &row.subject.unwrap_or_default(),
                empty_subject,
            ),
            body,
            thread_id: Some(thread_id),
            reply_to_message_id: Some(binding.message_id.clone()),
            // The identity's signature, chosen the way the composer does.
            signature_variant: Some("auto".into()),
            ..Default::default()
        }),
    })
}

/// Queue the reply through the outbox, or say why the app has to open.
pub(crate) async fn queue_reply(
    app: &AppHandle,
    pool: &SqlitePool,
    state: &crate::AppState,
    binding: &ReplyBinding,
    text: &str,
) -> Result<ReplyOutcome, String> {
    let empty_subject = crate::commands::ui_strings::current().notification_reply_subject_fallback;
    match plan_reply(pool, binding, text, &empty_subject).await? {
        ReplyPlan::OpenApp {
            thread_id,
            text,
            chat,
        } => Ok(ReplyOutcome::OpenApp {
            thread_id,
            text,
            chat,
        }),
        ReplyPlan::Send { account_id, input } => {
            let thread_id = binding.thread_id.clone();
            send_message_inner(
                app.clone(),
                state,
                pool,
                account_id,
                *input,
                SendMode::Composer,
                None,
            )
            .await
            .map_err(|error| error.encoded())?;
            Ok(ReplyOutcome::Queued { thread_id })
        }
    }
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
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&pool)
            .await
            .unwrap();
        for (id, email, kind) in [
            ("a", "me@example.test", "email"),
            ("b", "other@example.test", "email"),
            ("feed", "feed@example.test", "rss"),
        ] {
            sqlx::query(
                "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref,
                                       kind, created_at, updated_at)
                 VALUES (?, ?, ?, 'imap', '{}', '', ?, '', '')",
            )
            .bind(id)
            .bind(id)
            .bind(email)
            .bind(kind)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO account_aliases (id, account_id, email, created_at, updated_at)
             VALUES ('al', 'a', 'alias@example.test', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    struct Mail<'a> {
        id: &'a str,
        account: &'a str,
        reply_to: Option<&'a str>,
        headers: Option<&'a str>,
        chat: bool,
        subject: &'a str,
    }

    impl<'a> Mail<'a> {
        fn new(id: &'a str) -> Self {
            Self {
                id,
                account: "a",
                reply_to: None,
                headers: None,
                chat: false,
                subject: "Lunch",
            }
        }

        async fn insert(&self, pool: &SqlitePool) {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address,
                                       to_addresses, subject, reply_to, raw_headers, chat_version,
                                       date, created_at, updated_at)
                 VALUES (?, ?, 'f', 't', 'boss@example.test', '[]', ?, ?, ?, ?, '', '', '')",
            )
            .bind(self.id)
            .bind(self.account)
            .bind(self.subject)
            .bind(self.reply_to)
            .bind(self.headers)
            .bind(self.chat.then_some("1.0"))
            .execute(pool)
            .await
            .unwrap();
        }
    }

    fn binding(id: &str) -> ReplyBinding {
        ReplyBinding {
            message_id: id.into(),
            thread_id: "t".into(),
            account_id: Some("a".into()),
        }
    }

    async fn plan(pool: &SqlitePool, id: &str, text: &str) -> Result<ReplyPlan, String> {
        plan_reply(pool, &binding(id), text, "Reply").await
    }

    fn sent(plan: ReplyPlan) -> OutgoingMessageInput {
        match plan {
            ReplyPlan::Send { input, .. } => *input,
            other => panic!("expected a send, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn target_prefers_reply_to_over_from() {
        let pool = pool().await;
        Mail {
            reply_to: Some("[\"desk@example.test\"]"),
            ..Mail::new("m1")
        }
        .insert(&pool)
        .await;
        Mail::new("m2").insert(&pool).await;
        assert_eq!(
            sent(plan(&pool, "m1", "ok").await.unwrap()).to,
            ["desk@example.test"]
        );
        let plain = sent(plan(&pool, "m2", "ok").await.unwrap());
        assert_eq!(
            (plain.to[0].as_str(), plain.subject.as_str()),
            ("boss@example.test", "Re: Lunch")
        );
    }

    #[tokio::test]
    async fn an_owned_reply_to_is_skipped_like_in_the_composer() {
        let pool = pool().await;
        // An alias of this account and the address of another account.
        for (id, own) in [
            ("alias", "alias@example.test"),
            ("other", "other@example.test"),
        ] {
            Mail {
                reply_to: Some(&format!("[\"{own}\"]")),
                ..Mail::new(id)
            }
            .insert(&pool)
            .await;
            assert_eq!(
                sent(plan(&pool, id, "ok").await.unwrap()).to,
                ["boss@example.test"]
            );
        }
    }

    #[tokio::test]
    async fn nothing_foreign_to_reply_to_opens_the_app() {
        let pool = pool().await;
        sqlx::query("UPDATE accounts SET email = 'boss@example.test' WHERE id = 'b'")
            .execute(&pool)
            .await
            .unwrap();
        Mail::new("m").insert(&pool).await;
        assert!(matches!(
            plan(&pool, "m", "ok").await.unwrap(),
            ReplyPlan::OpenApp { chat: false, .. }
        ));
    }

    #[tokio::test]
    async fn a_list_reply_to_opens_the_app_but_a_plain_list_post_does_not() {
        let pool = pool().await;
        let headers = "From: x\nList-Id: <dev.lists.example.test>\nSubject: s";
        Mail {
            reply_to: Some("[\"dev@lists.example.test\"]"),
            headers: Some(headers),
            ..Mail::new("with-reply-to")
        }
        .insert(&pool)
        .await;
        Mail {
            headers: Some(headers),
            ..Mail::new("no-reply-to")
        }
        .insert(&pool)
        .await;
        let opened = plan(&pool, "with-reply-to", "ok").await.unwrap();
        assert!(matches!(opened, ReplyPlan::OpenApp { chat: false, .. }));
        assert_eq!(
            sent(plan(&pool, "no-reply-to", "ok").await.unwrap()).to,
            ["boss@example.test"]
        );
    }

    #[tokio::test]
    async fn a_chat_thread_is_never_sent_from_the_banner() {
        let pool = pool().await;
        Mail {
            chat: true,
            ..Mail::new("c")
        }
        .insert(&pool)
        .await;
        match plan(&pool, "c", "hi there").await.unwrap() {
            ReplyPlan::OpenApp {
                chat,
                text,
                thread_id,
            } => {
                assert!(chat);
                assert_eq!((text.as_str(), thread_id.as_str()), ("hi there", "t"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn the_whole_text_is_queued_whatever_its_length() {
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        for length in [3999, 4000, 4001, 20_000] {
            let text = "ä".repeat(length);
            let input = sent(plan(&pool, "m", &format!("  {text}\n")).await.unwrap());
            assert_eq!(input.body, text, "{length} characters");
        }
    }

    #[tokio::test]
    async fn the_banner_has_to_match_message_thread_and_account() {
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let mut wrong_thread = binding("m");
        wrong_thread.thread_id = "elsewhere".into();
        let mut wrong_account = binding("m");
        wrong_account.account_id = Some("b".into());
        let mut old_banner = binding("m");
        old_banner.account_id = None;
        assert!(plan_reply(&pool, &wrong_thread, "x", "Reply")
            .await
            .is_err());
        assert!(plan_reply(&pool, &wrong_account, "x", "Reply")
            .await
            .is_err());
        assert!(plan_reply(&pool, &old_banner, "x", "Reply").await.is_ok());
        assert!(plan(&pool, "gone", "x").await.is_err());
        assert!(plan(&pool, "m", " \n ").await.is_err());
    }

    #[tokio::test]
    async fn only_email_accounts_can_be_answered() {
        let pool = pool().await;
        Mail {
            account: "feed",
            ..Mail::new("rss")
        }
        .insert(&pool)
        .await;
        let mut feed = binding("rss");
        feed.account_id = None;
        assert!(plan_reply(&pool, &feed, "x", "Reply").await.is_err());
    }

    #[tokio::test]
    async fn the_subject_follows_the_composer_and_the_signature_is_applied() {
        let pool = pool().await;
        Mail {
            subject: "",
            ..Mail::new("empty")
        }
        .insert(&pool)
        .await;
        Mail {
            subject: "AW: Mittag",
            ..Mail::new("aw")
        }
        .insert(&pool)
        .await;
        let empty = plan_reply(&pool, &binding("empty"), "x", "Antwort")
            .await
            .unwrap();
        assert_eq!(sent(empty).subject, "Antwort");
        assert_eq!(
            sent(plan(&pool, "aw", "x").await.unwrap()).subject,
            "AW: Mittag"
        );

        satchel_core::db::signatures::SignatureRepository::new(&pool)
            .upsert(satchel_core::db::signatures::SignatureUpsertRequest {
                id: None,
                account_id: "a".into(),
                name: "Work".into(),
                body_text: "-- \nTom".into(),
                body_html: None,
                short_body_text: String::new(),
                short_body_html: None,
                assets: Vec::new(),
                is_default: true,
            })
            .await
            .unwrap();
        let mut input = sent(plan(&pool, "aw", "Thanks").await.unwrap());
        crate::commands::messages::apply_selected_signature(&pool, "a", &mut input)
            .await
            .unwrap();
        assert!(input.body.starts_with("Thanks"), "{}", input.body);
        assert!(input.body.contains("Tom"), "{}", input.body);
    }
}
