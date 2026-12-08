//! Quick reply typed into a mail notification (macOS `UNTextInputNotificationAction`).
//!
//! The text-input Reply is only offered when the banner can send it safely
//! (see [`banner_reply`]); every other banner gets a Reply that opens the
//! composer, without text. The reply goes through `send_message_inner` in
//! composer mode, so it is queued in the outbox with the undo-send window and
//! the identity's signature like any other send. It is never sent directly.
//! Typed text never travels through an app event: when the send cannot go out
//! after all, it is saved as a reply draft.

// Only the macOS delegate calls this; Linux builds it for the tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use satchel_core::drafts::DraftInput;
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

/// What a banner's Reply button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BannerReply {
    /// Text input in the banner; the reply is queued through the outbox.
    Direct,
    /// Opens the reply composer (the chat composer for a chat thread).
    Composer,
    /// No Reply: the sender cannot be answered (feeds, webhooks).
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListStatus {
    List,
    NotList,
    /// Not established; a direct reply must not assume it is a person.
    Unknown,
}

/// Whether a message came through a mailing list.
///
/// Interim rule: `raw_headers` is NULL for normally synced mail, so most mail
/// is `Unknown` here and only gets the composer's Reply. To be rewired to the
/// ingest-time `messages.list_id` column.
pub(crate) async fn message_list_status(
    pool: &SqlitePool,
    message_id: &str,
) -> Result<ListStatus, String> {
    let (unsubscribe, headers): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT list_unsubscribe, raw_headers FROM messages WHERE id = ?")
            .bind(message_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| format!("load list status: {error}"))?
            .ok_or_else(|| "message is gone".to_string())?;
    let has_list_id = headers.as_deref().is_some_and(|headers| {
        headers.lines().any(|line| {
            line.trim_start()
                .to_ascii_lowercase()
                .starts_with("list-id:")
        })
    });
    Ok(
        if has_list_id || unsubscribe.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            ListStatus::List
        } else if headers.is_some() {
            ListStatus::NotList
        } else {
            ListStatus::Unknown
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Safety {
    NotEmail,
    Chat,
    /// Email, but not answerable straight from a banner.
    Unsafe,
    Safe,
}

struct Resolved {
    account_id: String,
    thread_id: String,
    subject: String,
    /// The composer's default target, when there is a real one.
    target: Option<String>,
    safety: Safety,
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    account_id: String,
    thread_id: Option<String>,
    subject: Option<String>,
    from_address: String,
    reply_to: Option<String>,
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

/// The address providers store when a message had no usable From
/// (`unknown@imap.local`, `unknown@gmail.local`, ...).
fn is_placeholder(address: &str) -> bool {
    let address = address.trim().to_ascii_lowercase();
    address
        .split_once('@')
        .is_some_and(|(local, domain)| local == "unknown" && domain.ends_with(".local"))
}

/// The composer's default reply target (`preferredExternalReplyAddress`):
/// Reply-To, else From, skipping anything the user owns.
fn pick_target(reply_to: Option<&str>, from: &str, own: &[String]) -> Option<String> {
    let owned = |address: &str| own.iter().any(|o| o == &address.trim().to_lowercase());
    [reply_to.unwrap_or(""), from]
        .into_iter()
        .map(str::trim)
        .find(|address| !address.is_empty() && !owned(address))
        .map(str::to_string)
}

async fn resolve(pool: &SqlitePool, message_id: &str) -> Result<Resolved, String> {
    let row = sqlx::query_as::<_, TargetRow>(
        "SELECT account_id, thread_id, subject, from_address, reply_to
         FROM messages WHERE id = ? LIMIT 1",
    )
    .bind(message_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load reply target: {error}"))?
    .ok_or_else(|| "reply target message is gone".to_string())?;
    let thread_id = row.thread_id.clone().unwrap_or_default();
    let resolved = |target: Option<String>, safety: Safety| Resolved {
        account_id: row.account_id.clone(),
        thread_id: thread_id.clone(),
        subject: row.subject.clone().unwrap_or_default(),
        target,
        safety,
    };

    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM accounts WHERE id = ?")
        .bind(&row.account_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load account kind: {error}"))?;
    if kind.as_deref() != Some("email") {
        return Ok(resolved(None, Safety::NotEmail));
    }
    // A chat reply needs the recipient, encryption and signing checks, and
    // possibly a confirmation; the banner shows none of them.
    let mut conn = pool
        .acquire()
        .await
        .map_err(|error| format!("reply connection: {error}"))?;
    let chat = satchel_core::db::chats::holds_chat(&mut conn, &thread_id)
        .await
        .map_err(|error| format!("chat lookup: {error}"))?;
    drop(conn);
    if chat {
        return Ok(resolved(None, Safety::Chat));
    }

    let own = own_addresses(pool).await?;
    let reply_to = parse_address_json(row.reply_to.clone()).into_iter().next();
    let target = pick_target(reply_to.as_deref(), &row.from_address, &own)
        .filter(|address| !is_placeholder(address));
    let safe = target.is_some()
        && !is_placeholder(&row.from_address)
        && message_list_status(pool, message_id).await? == ListStatus::NotList;
    Ok(resolved(
        target,
        if safe { Safety::Safe } else { Safety::Unsafe },
    ))
}

/// Chosen when the banner is posted: text input only where a direct reply is
/// safe. An unreadable message gets the composer, never the text field.
pub(crate) async fn banner_reply(pool: &SqlitePool, message_id: &str) -> BannerReply {
    match resolve(pool, message_id).await {
        Ok(resolved) => match resolved.safety {
            Safety::Safe => BannerReply::Direct,
            Safety::NotEmail => BannerReply::Unavailable,
            Safety::Chat | Safety::Unsafe => BannerReply::Composer,
        },
        Err(_) => BannerReply::Composer,
    }
}

/// A reply ready to go: the send, when it is still safe, and the draft that
/// keeps the text when it is not.
#[derive(Debug)]
pub(crate) struct ReplyPlan {
    pub account_id: String,
    pub send: Option<Box<OutgoingMessageInput>>,
    pub draft: Box<DraftInput>,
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
    let resolved = resolve(pool, &binding.message_id).await?;
    // The banner names message, thread and account; all three must still agree.
    if resolved.thread_id != binding.thread_id
        || binding
            .account_id
            .as_deref()
            .is_some_and(|account| account != resolved.account_id)
    {
        return Err("notification does not match its message".into());
    }
    if resolved.safety == Safety::NotEmail {
        return Err("only email accounts can be replied to".into());
    }
    let subject = crate::email::subject::reply_subject(&resolved.subject, empty_subject);
    let draft: DraftInput = serde_json::from_value(serde_json::json!({
        "account_id": resolved.account_id,
        "thread_id": resolved.thread_id,
        "to": resolved.target.iter().collect::<Vec<_>>(),
        "subject": subject,
        "body": body,
        "signature_variant": "auto",
        "send_options": { "reply_to_message_id": binding.message_id },
    }))
    .map_err(|error| format!("build reply draft: {error}"))?;
    let send = match (resolved.safety, resolved.target) {
        (Safety::Safe, Some(target)) => Some(Box::new(OutgoingMessageInput {
            to: vec![target],
            subject,
            body,
            thread_id: Some(resolved.thread_id),
            reply_to_message_id: Some(binding.message_id.clone()),
            // The identity's signature, chosen the way the composer does.
            signature_variant: Some("auto".into()),
            ..Default::default()
        })),
        _ => None,
    };
    Ok(ReplyPlan {
        account_id: resolved.account_id,
        send,
        draft: Box::new(draft),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplyOutcome {
    Queued { thread_id: String },
    SavedAsDraft { thread_id: String },
}

/// Save the reply as a draft bound to the displayed message.
pub(crate) async fn save_reply_draft(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    draft: &DraftInput,
) -> Result<String, String> {
    satchel_core::drafts::save(pool, queue, draft)
        .await
        .map(|(saved, _)| saved.id)
        .map_err(|error| format!("save reply draft: {error:?}"))
}

/// Queue the reply through the outbox. If it cannot go out (the message
/// changed since the banner was posted, or the queue refused it) the text is
/// saved as a reply draft instead of being lost.
pub(crate) async fn deliver_reply(
    app: &AppHandle,
    pool: &SqlitePool,
    state: &crate::AppState,
    binding: &ReplyBinding,
    text: &str,
) -> Result<ReplyOutcome, String> {
    use tauri::Emitter;
    let empty_subject = crate::commands::ui_strings::current().notification_reply_subject_fallback;
    let plan = plan_reply(pool, binding, text, &empty_subject).await?;
    let thread_id = binding.thread_id.clone();
    if let Some(input) = plan.send {
        match send_message_inner(
            app.clone(),
            state,
            pool,
            plan.account_id,
            *input,
            SendMode::Composer,
            None,
        )
        .await
        {
            Ok(_) => return Ok(ReplyOutcome::Queued { thread_id }),
            Err(error) => {
                tracing::warn!(target: "notify", "quick reply not queued: {}", error.encoded());
            }
        }
    }
    save_reply_draft(pool, &state.queue, &plan.draft).await?;
    let _ = app.emit("drafts:changed", ());
    Ok(ReplyOutcome::SavedAsDraft { thread_id })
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
        from: &'a str,
        reply_to: Option<&'a str>,
        headers: Option<&'a str>,
        chat: bool,
        subject: &'a str,
    }

    impl<'a> Mail<'a> {
        /// A plain person-to-person mail whose headers are known to carry no
        /// List-Id.
        fn new(id: &'a str) -> Self {
            Self {
                id,
                account: "a",
                from: "boss@example.test",
                reply_to: None,
                headers: Some("Subject: s"),
                chat: false,
                subject: "Lunch",
            }
        }

        async fn insert(&self, pool: &SqlitePool) {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address,
                                       to_addresses, subject, reply_to, raw_headers, chat_version,
                                       date, created_at, updated_at)
                 VALUES (?, ?, 'f', 't', ?, '[]', ?, ?, ?, ?, '', '', '')",
            )
            .bind(self.id)
            .bind(self.account)
            .bind(self.from)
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
        *plan.send.expect("expected a direct send")
    }

    async fn mode(pool: &SqlitePool, mail: Mail<'_>) -> BannerReply {
        mail.insert(pool).await;
        banner_reply(pool, mail.id).await
    }

    #[tokio::test]
    async fn only_a_known_person_to_person_mail_gets_the_text_field() {
        let pool = pool().await;
        assert_eq!(mode(&pool, Mail::new("ok")).await, BannerReply::Direct);
        // Chat: the chat composer, never a text field.
        let chat = Mail {
            chat: true,
            ..Mail::new("chat")
        };
        assert_eq!(mode(&pool, chat).await, BannerReply::Composer);
        // Placeholder senders are unresolved.
        for (id, from) in [("p1", "unknown@imap.local"), ("p2", "Unknown@Gmail.local")] {
            let mail = Mail {
                from,
                ..Mail::new(id)
            };
            assert_eq!(mode(&pool, mail).await, BannerReply::Composer, "{from}");
        }
        // Our own address (account, alias, another account) leaves no target.
        sqlx::query("UPDATE accounts SET email = 'boss@example.test' WHERE id = 'b'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(mode(&pool, Mail::new("own")).await, BannerReply::Composer);
        // Not known to be a non-list: NULL headers, or a List-Id.
        let unknown = Mail {
            headers: None,
            ..Mail::new("unknown")
        };
        assert_eq!(mode(&pool, unknown).await, BannerReply::Composer);
        let list = Mail {
            headers: Some("List-Id: <dev.example.test>"),
            ..Mail::new("list")
        };
        assert_eq!(mode(&pool, list).await, BannerReply::Composer);
        // Feeds and webhooks cannot be answered at all.
        let feed = Mail {
            account: "feed",
            ..Mail::new("rss")
        };
        assert_eq!(mode(&pool, feed).await, BannerReply::Unavailable);
        // A message that is gone falls back to the composer.
        assert_eq!(banner_reply(&pool, "gone").await, BannerReply::Composer);
    }

    #[tokio::test]
    async fn list_status_reads_headers_and_unsubscribe() {
        let pool = pool().await;
        Mail::new("plain").insert(&pool).await;
        Mail {
            headers: None,
            ..Mail::new("null")
        }
        .insert(&pool)
        .await;
        Mail {
            headers: Some("From: x\nList-ID: <a.b>"),
            ..Mail::new("list")
        }
        .insert(&pool)
        .await;
        Mail {
            headers: None,
            ..Mail::new("unsub")
        }
        .insert(&pool)
        .await;
        sqlx::query(
            "UPDATE messages SET list_unsubscribe = '<mailto:u@x.test>' WHERE id = 'unsub'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let status = |id: &'static str| {
            let pool = pool.clone();
            async move { message_list_status(&pool, id).await.unwrap() }
        };
        assert_eq!(status("plain").await, ListStatus::NotList);
        assert_eq!(status("null").await, ListStatus::Unknown);
        assert_eq!(status("list").await, ListStatus::List);
        assert_eq!(status("unsub").await, ListStatus::List);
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

    /// The state changed after the banner was posted: no send, but the text
    /// survives as a draft bound to the displayed message.
    #[tokio::test]
    async fn an_unsafe_plan_keeps_the_text_as_a_bound_draft() {
        let pool = pool().await;
        Mail {
            chat: true,
            ..Mail::new("chat")
        }
        .insert(&pool)
        .await;
        Mail {
            headers: Some("List-Id: <x.y>"),
            ..Mail::new("list")
        }
        .insert(&pool)
        .await;
        for id in ["chat", "list"] {
            let plan = plan(&pool, id, " hi there \n").await.unwrap();
            assert!(plan.send.is_none(), "{id}");
            assert_eq!(plan.draft.body, "hi there");
            assert_eq!(plan.draft.thread_id.as_deref(), Some("t"));
            assert_eq!(plan.draft.account_id, "a");
            assert_eq!(
                plan.draft.send_options.as_ref().unwrap()["reply_to_message_id"],
                id
            );
        }
        // Without a real target the draft has an empty To, never a placeholder.
        Mail {
            from: "unknown@imap.local",
            ..Mail::new("ph")
        }
        .insert(&pool)
        .await;
        let placeholder = plan(&pool, "ph", "x").await.unwrap();
        assert!(placeholder.send.is_none() && placeholder.draft.to.is_empty());
    }

    #[tokio::test]
    async fn the_draft_is_stored_with_its_reply_binding() {
        let pool = pool().await;
        Mail {
            chat: true,
            ..Mail::new("chat")
        }
        .insert(&pool)
        .await;
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, message_count,
                                  unread_count, workflow_state, created_at, updated_at)
             VALUES ('t', 'a', 'Lunch', '', 1, 0, 'inbox', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let plan = plan(&pool, "chat", "typed text").await.unwrap();
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let id = save_reply_draft(&pool, &queue, &plan.draft).await.unwrap();
        let saved = satchel_core::drafts::list(&pool).await.unwrap();
        let saved = saved
            .iter()
            .find(|draft| draft.id == id)
            .expect("draft listed");
        assert_eq!(saved.body, "typed text");
        assert_eq!(saved.thread_id.as_deref(), Some("t"));
        assert_eq!(
            saved.send_options.as_ref().unwrap()["reply_to_message_id"],
            "chat"
        );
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
