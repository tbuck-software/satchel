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
    parse_address_json, send_message_tracked, OutgoingMessageInput, SendMode,
};

/// The notification a reply answers: the thread and account it displayed.
#[derive(Debug, Clone)]
pub(crate) struct ReplyBinding {
    pub message_id: String,
    pub thread_id: String,
    /// Absent on banners delivered before the account travelled in `userInfo`.
    pub account_id: Option<String>,
    /// The address the banner promised to send to: local part as written, domain lower-cased. A reply goes out
    /// only if it still resolves to exactly this one.
    pub target: Option<String>,
}

pub(crate) fn normalize_target(address: &str) -> String {
    // The local part is case-sensitive in principle: keep it, fold the domain.
    let address = address.trim();
    match address.rsplit_once('@') {
        Some((local, domain)) => format!("{local}@{}", domain.to_ascii_lowercase()),
        None => address.to_string(),
    }
}

/// What a banner's Reply button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerReply {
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
/// `List`: a stored `list_id` (or a List-Id in stored headers the data repair
/// has not reached yet). `NotList` only when that can be proven: `list_id` is
/// empty and the message was ingested with the column (`provider_size` is set
/// at ingest) or its stored headers show no List-Id, and it carries no
/// List-Unsubscribe. Everything else, including mail from before the column,
/// is `Unknown`.
pub(crate) async fn message_list_status(
    pool: &SqlitePool,
    message_id: &str,
) -> Result<ListStatus, String> {
    let (list_id, unsubscribe, headers, provider_size): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT list_id, list_unsubscribe, raw_headers, provider_size FROM messages WHERE id = ?",
    )
    .bind(message_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load list status: {error}"))?
    .ok_or_else(|| "message is gone".to_string())?;
    let header_list_id = headers
        .as_deref()
        .and_then(satchel_core::providers::traits::list_id_from_headers);
    Ok(if list_id.is_some() || header_list_id.is_some() {
        ListStatus::List
    } else if unsubscribe.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        ListStatus::Unknown
    } else if provider_size.is_some() || headers.is_some() {
        ListStatus::NotList
    } else {
        ListStatus::Unknown
    })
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
    from_mailbox_count: Option<i64>,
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
        "SELECT account_id, thread_id, subject, from_address, reply_to, from_mailbox_count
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
    // The sender is checked on its own, whatever the reply target is: our own
    // alias with an external Reply-To, or a From without a mailbox, is not a
    // person the banner may answer.
    let safe = target.is_some()
        // Providers keep only the first From address: it must have been the only one.
        && row.from_mailbox_count == Some(1)
        && is_external_mailbox(&row.from_address, &own)
        && message_list_status(pool, message_id).await? == ListStatus::NotList;
    Ok(resolved(
        target,
        if safe { Safety::Safe } else { Safety::Unsafe },
    ))
}

/// `From` is exactly one mailbox: an address, not a display name alone or a
/// group, that is neither a placeholder nor one of ours.
fn is_external_mailbox(from: &str, own: &[String]) -> bool {
    let from = from.trim();
    let single = from.matches('@').count() == 1
        && !from.contains(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '<' | '>' | ':'));
    let (local, domain) = from.split_once('@').unwrap_or(("", ""));
    single
        && !local.is_empty()
        && !domain.is_empty()
        && !is_placeholder(from)
        && !own.iter().any(|o| o == &from.to_ascii_lowercase())
}

/// Chosen when the banner is posted: text input only where a direct reply is
/// safe. An unreadable message gets the composer, never the text field. The
/// second value is the target the banner promises, for the reply to check.
pub(crate) async fn banner_reply(
    pool: &SqlitePool,
    message_id: &str,
) -> (BannerReply, Option<String>) {
    match resolve(pool, message_id).await {
        Ok(resolved) => match resolved.safety {
            Safety::Safe => (
                BannerReply::Direct,
                resolved.target.as_deref().map(normalize_target),
            ),
            Safety::NotEmail => (BannerReply::Unavailable, None),
            Safety::Chat | Safety::Unsafe => (BannerReply::Composer, None),
        },
        Err(_) => (BannerReply::Composer, None),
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
    let mut draft: DraftInput = serde_json::from_value(serde_json::json!({
        "account_id": resolved.account_id,
        "thread_id": resolved.thread_id,
        "to": resolved.target.iter().collect::<Vec<_>>(),
        "subject": subject,
        "body": body,
        "signature_variant": "auto",
        "send_options": { "reply_to_message_id": binding.message_id },
    }))
    .map_err(|error| format!("build reply draft: {error}"))?;
    // The recipient may have changed since the banner was posted (a new
    // Reply-To, an alias added): then nothing is sent and the draft has no To.
    let promised = binding.target.as_deref();
    let target_changed = resolved.target.as_deref().map(normalize_target).as_deref() != promised;
    if target_changed {
        draft.to.clear();
    }
    let send = match (resolved.safety, resolved.target) {
        (Safety::Safe, Some(_)) if !target_changed => Some(Box::new(OutgoingMessageInput {
            // Exactly the spelling the banner promised.
            to: vec![promised.unwrap_or_default().to_string()],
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
    Queued {
        thread_id: String,
    },
    SavedAsDraft {
        thread_id: String,
    },
    /// The send was enqueued and then failed; the Outbox item is the copy.
    InOutbox {
        thread_id: String,
    },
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

/// A draft for text whose plan could not be made at all (message deleted or
/// moved, account changed). It has no recipient and keeps only the bindings
/// that still verify; it needs just an account that still exists.
pub(crate) async fn fallback_draft(
    pool: &SqlitePool,
    binding: &ReplyBinding,
    text: &str,
    empty_subject: &str,
) -> Result<Box<DraftInput>, String> {
    let body = text.trim().to_string();
    if body.is_empty() {
        return Err("reply is empty".into());
    }
    let message: Option<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT account_id, thread_id, subject FROM messages WHERE id = ?")
            .bind(&binding.message_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| format!("load reply message: {error}"))?;
    let account_id = match (&binding.account_id, &message) {
        (Some(account), _) => account.clone(),
        (None, Some((account, _, _))) => account.clone(),
        (None, None) => sqlx::query_scalar("SELECT account_id FROM threads WHERE id = ?")
            .bind(&binding.thread_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| format!("load reply thread: {error}"))?
            .ok_or_else(|| "reply has no account left".to_string())?,
    };
    let account_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ? AND kind = 'email')")
            .bind(&account_id)
            .fetch_one(pool)
            .await
            .map_err(|error| format!("load reply account: {error}"))?;
    if !account_exists {
        return Err("the reply's account no longer exists".into());
    }
    let verified = message.as_ref().filter(|(account, thread, _)| {
        *account == account_id && thread.as_deref() == Some(binding.thread_id.as_str())
    });
    let thread_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM threads WHERE id = ? AND account_id = ?)")
            .bind(&binding.thread_id)
            .bind(&account_id)
            .fetch_one(pool)
            .await
            .map_err(|error| format!("load reply thread: {error}"))?;
    let subject = crate::email::subject::reply_subject(
        verified
            .and_then(|(_, _, subject)| subject.as_deref())
            .unwrap_or(""),
        empty_subject,
    );
    serde_json::from_value(serde_json::json!({
        "account_id": account_id,
        "thread_id": (thread_exists || verified.is_some()).then_some(&binding.thread_id),
        "to": [],
        "subject": subject,
        "body": body,
        "signature_variant": "auto",
        "send_options": verified.map(|_| serde_json::json!({ "reply_to_message_id": binding.message_id })),
    }))
    .map(Box::new)
    .map_err(|error| format!("build reply draft: {error}"))
}

/// A send that returned an error: if this attempt had already created an
/// Outbox item (`enqueued`, its own queue id), that item is the recovery copy
/// and a draft would be a second chance to send; otherwise nothing exists yet
/// and the text becomes a draft.
pub(crate) async fn settle_unsent(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    plan: &ReplyPlan,
    enqueued: Option<String>,
    thread_id: String,
) -> Result<ReplyOutcome, String> {
    if enqueued.is_some() {
        return Ok(ReplyOutcome::InOutbox { thread_id });
    }
    save_reply_draft(pool, queue, &plan.draft).await?;
    Ok(ReplyOutcome::SavedAsDraft { thread_id })
}

/// Queue the reply through the outbox. Whatever cannot go out keeps its text:
/// as a draft when nothing was enqueued, as the failed Outbox item when it was.
pub(crate) async fn deliver_reply(
    app: &AppHandle,
    pool: &SqlitePool,
    state: &crate::AppState,
    binding: &ReplyBinding,
    text: &str,
) -> Result<ReplyOutcome, String> {
    use tauri::Emitter;
    let empty_subject = crate::commands::ui_strings::current().notification_reply_subject_fallback;
    let thread_id = binding.thread_id.clone();
    let plan = match plan_reply(pool, binding, text, &empty_subject).await {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(target: "notify", "quick reply has no plan: {error}");
            let draft = fallback_draft(pool, binding, text, &empty_subject).await?;
            save_reply_draft(pool, &state.queue, &draft).await?;
            let _ = app.emit("drafts:changed", ());
            return Ok(ReplyOutcome::SavedAsDraft { thread_id });
        }
    };
    let mut enqueued = None;
    if let Some(input) = plan.send.clone() {
        match send_message_tracked(
            app.clone(),
            state,
            pool,
            plan.account_id.clone(),
            *input,
            SendMode::Composer,
            None,
            &mut enqueued,
        )
        .await
        {
            Ok(_) => return Ok(ReplyOutcome::Queued { thread_id }),
            Err(error) => {
                tracing::warn!(target: "notify", "quick reply not queued: {}", error.encoded());
            }
        }
        let outcome = settle_unsent(pool, &state.queue, &plan, enqueued, thread_id).await?;
        let _ = app.emit("drafts:changed", ());
        return Ok(outcome);
    }
    save_reply_draft(pool, &state.queue, &plan.draft).await?;
    let _ = app.emit("drafts:changed", ());
    Ok(ReplyOutcome::SavedAsDraft { thread_id })
}

/// Where a click on the banner's composer Reply goes: the chat conversation
/// for a chat, otherwise the reply to exactly the announced message — provided
/// it is still that thread's message.
pub(crate) async fn reply_target(
    pool: &SqlitePool,
    binding: &ReplyBinding,
) -> crate::commands::notification_navigation::NotificationTarget {
    use crate::commands::notification_navigation::{NotificationAction, NotificationTarget};
    let open = || NotificationTarget::open(binding.thread_id.clone());
    let Ok(mut conn) = pool.acquire().await else {
        return open();
    };
    let chat = satchel_core::db::chats::holds_chat(&mut conn, &binding.thread_id)
        .await
        .unwrap_or(false);
    drop(conn);
    if chat {
        return NotificationTarget {
            action: NotificationAction::Chat,
            ..open()
        };
    }
    let verified: Option<String> =
        sqlx::query_scalar("SELECT account_id FROM messages WHERE id = ? AND thread_id = ?")
            .bind(&binding.message_id)
            .bind(&binding.thread_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    match verified {
        Some(account) if binding.account_id.as_deref().is_none_or(|a| a == account) => {
            NotificationTarget {
                message_id: Some(binding.message_id.clone()),
                action: NotificationAction::Reply,
                ..open()
            }
        }
        _ => open(),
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
        from: &'a str,
        reply_to: Option<&'a str>,
        headers: Option<&'a str>,
        chat: bool,
        subject: &'a str,
        from_count: Option<i64>,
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
                from_count: Some(1),
            }
        }

        async fn insert(&self, pool: &SqlitePool) {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address,
                                       to_addresses, subject, reply_to, raw_headers, chat_version,
                                       from_mailbox_count, date, created_at, updated_at)
                 VALUES (?, ?, 'f', 't', ?, '[]', ?, ?, ?, ?, ?, '', '', '')",
            )
            .bind(self.id)
            .bind(self.account)
            .bind(self.from)
            .bind(self.subject)
            .bind(self.reply_to)
            .bind(self.headers)
            .bind(self.chat.then_some("1.0"))
            .bind(self.from_count)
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
            target: None,
        }
    }

    /// The banner as it was posted: it promised the target resolved then.
    async fn posted(pool: &SqlitePool, id: &str) -> ReplyBinding {
        ReplyBinding {
            target: banner_reply(pool, id).await.1,
            ..binding(id)
        }
    }

    async fn plan(pool: &SqlitePool, id: &str, text: &str) -> Result<ReplyPlan, String> {
        plan_reply(pool, &posted(pool, id).await, text, "Reply").await
    }

    fn sent(plan: ReplyPlan) -> OutgoingMessageInput {
        *plan.send.expect("expected a direct send")
    }

    async fn mode(pool: &SqlitePool, mail: Mail<'_>) -> BannerReply {
        mail.insert(pool).await;
        banner_reply(pool, mail.id).await.0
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
        assert_eq!(banner_reply(&pool, "gone").await.0, BannerReply::Composer);
    }

    #[tokio::test]
    async fn list_status_is_list_not_list_or_unknown() {
        let pool = pool().await;
        // Known non-list: ingested with the column (provider_size), or headers
        // that show no List-Id.
        Mail {
            headers: None,
            ..Mail::new("sized")
        }
        .insert(&pool)
        .await;
        sqlx::query("UPDATE messages SET provider_size = 1200 WHERE id = 'sized'")
            .execute(&pool)
            .await
            .unwrap();
        Mail::new("headers").insert(&pool).await;
        // List: the column, or an unrepaired header.
        Mail {
            headers: None,
            ..Mail::new("column")
        }
        .insert(&pool)
        .await;
        sqlx::query("UPDATE messages SET list_id = 'dev.example.test' WHERE id = 'column'")
            .execute(&pool)
            .await
            .unwrap();
        Mail {
            headers: Some("From: x\nList-ID: <a.b>"),
            ..Mail::new("header")
        }
        .insert(&pool)
        .await;
        // Unknown: nothing proves it (mail from before the column), or a
        // List-Unsubscribe without a List-Id.
        Mail {
            headers: None,
            ..Mail::new("old")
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
            "UPDATE messages SET list_unsubscribe = '<mailto:u@x.test>', provider_size = 5
             WHERE id = 'unsub'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let status = |id: &'static str| {
            let pool = pool.clone();
            async move { message_list_status(&pool, id).await.unwrap() }
        };
        assert_eq!(status("sized").await, ListStatus::NotList);
        assert_eq!(status("headers").await, ListStatus::NotList);
        assert_eq!(status("column").await, ListStatus::List);
        assert_eq!(status("header").await, ListStatus::List);
        assert_eq!(status("old").await, ListStatus::Unknown);
        assert_eq!(status("unsub").await, ListStatus::Unknown);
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
        let empty = plan_reply(&pool, &posted(&pool, "empty").await, "x", "Antwort")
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

    #[tokio::test]
    async fn the_sender_is_checked_on_its_own() {
        let pool = pool().await;
        // Our own alias, with an external Reply-To that would be a fine target.
        let alias = Mail {
            from: "alias@example.test",
            reply_to: Some("[\"desk@example.test\"]"),
            ..Mail::new("alias")
        };
        assert_eq!(mode(&pool, alias).await, BannerReply::Composer);
        // A display name with no mailbox, and a From with two mailboxes.
        for (id, from) in [("name", "Alice Example"), ("two", "a@x.test, b@x.test")] {
            let mail = Mail {
                from,
                ..Mail::new(id)
            };
            assert_eq!(mode(&pool, mail).await, BannerReply::Composer, "{from}");
        }
    }

    #[tokio::test]
    async fn a_changed_recipient_sends_nothing() {
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let banner = posted(&pool, "m").await;
        assert_eq!(banner.target.as_deref(), Some("boss@example.test"));
        assert!(plan_reply(&pool, &banner, "ok", "Reply")
            .await
            .unwrap()
            .send
            .is_some());
        sqlx::query("UPDATE messages SET reply_to = '[\"other@elsewhere.test\"]' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let changed = plan_reply(&pool, &banner, "ok", "Reply").await.unwrap();
        assert!(changed.send.is_none());
        assert!(changed.draft.to.is_empty());
        assert_eq!(changed.draft.body, "ok");
        // A banner from before the target travelled promises nothing.
        let old = plan_reply(&pool, &binding("m"), "ok", "Reply")
            .await
            .unwrap();
        assert!(old.send.is_none());
    }

    /// Only the domain is case-insensitive: `Sales@` and `sales@` may be
    /// different mailboxes, so a case-only change sends nothing.
    #[tokio::test]
    async fn a_case_only_local_part_change_sends_nothing() {
        let pool = pool().await;
        Mail {
            from: "Sales@Example.Test",
            ..Mail::new("m")
        }
        .insert(&pool)
        .await;
        let banner = posted(&pool, "m").await;
        assert_eq!(banner.target.as_deref(), Some("Sales@example.test"));
        // The bound spelling is what goes out.
        let plan = plan_reply(&pool, &banner, "ok", "Reply").await.unwrap();
        let out = sent(plan);
        assert_eq!(out.to, vec!["Sales@example.test".to_string()]);
        // A different domain case alone is still the same recipient.
        sqlx::query("UPDATE messages SET from_address = 'Sales@EXAMPLE.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(plan_reply(&pool, &banner, "ok", "Reply")
            .await
            .unwrap()
            .send
            .is_some());
        sqlx::query("UPDATE messages SET from_address = 'sales@example.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let changed = plan_reply(&pool, &banner, "ok", "Reply").await.unwrap();
        assert!(changed.send.is_none());
        assert!(changed.draft.to.is_empty());
        // A banner posted with a lowercased target before this change.
        let old = ReplyBinding {
            target: Some("sales@example.test".into()),
            ..binding("m")
        };
        sqlx::query("UPDATE messages SET from_address = 'Sales@example.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let old = plan_reply(&pool, &old, "ok", "Reply").await.unwrap();
        assert!(old.send.is_none());
        assert!(old.draft.to.is_empty());
    }

    #[tokio::test]
    async fn inline_reply_needs_exactly_one_known_from_mailbox() {
        let pool = pool().await;
        for (id, count, want) in [
            ("one", Some(1), BannerReply::Direct),
            ("unknown", None, BannerReply::Composer),
            ("two", Some(2), BannerReply::Composer),
        ] {
            let mail = Mail {
                from_count: count,
                ..Mail::new(id)
            };
            assert_eq!(mode(&pool, mail).await, want, "{id}");
        }
    }

    #[tokio::test]
    async fn a_deleted_message_still_keeps_the_text_as_a_draft() {
        let pool = pool().await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        // Deleted, or moved to another thread: no plan, but a draft.
        assert!(plan(&pool, "gone", "typed").await.is_err());
        let draft = fallback_draft(&pool, &binding("gone"), " typed \n", "Reply")
            .await
            .unwrap();
        assert!(draft.to.is_empty() && draft.thread_id.is_none());
        assert_eq!(draft.send_options, None);
        assert_eq!(draft.subject, "Reply");
        let id = save_reply_draft(&pool, &queue, &draft).await.unwrap();
        let saved = satchel_core::drafts::list(&pool).await.unwrap();
        assert_eq!(saved.iter().find(|d| d.id == id).unwrap().body, "typed");

        // A message in another thread keeps no message binding.
        Mail::new("moved").insert(&pool).await;
        let mut elsewhere = binding("moved");
        elsewhere.thread_id = "other".into();
        let draft = fallback_draft(&pool, &elsewhere, "x", "Reply")
            .await
            .unwrap();
        assert_eq!(draft.send_options, None);
        // An account that is gone, or not an email account, gets no draft.
        let mut dead = binding("gone");
        dead.account_id = Some("nobody".into());
        assert!(fallback_draft(&pool, &dead, "x", "Reply").await.is_err());
        dead.account_id = Some("feed".into());
        assert!(fallback_draft(&pool, &dead, "x", "Reply").await.is_err());
        assert!(fallback_draft(&pool, &binding("gone"), "  ", "Reply")
            .await
            .is_err());
    }

    /// A permanent rejection with undo-send 0 fails after the Outbox item
    /// exists: that item, identified by this attempt's own queue id, is the
    /// copy, and no draft may be made beside it. Another send of the same
    /// reply in the queue proves nothing about this attempt.
    #[tokio::test]
    async fn only_this_attempts_own_outbox_item_prevents_the_draft() {
        let pool = pool().await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        Mail::new("m").insert(&pool).await;
        let plan = plan(&pool, "m", "hello").await.unwrap();
        sqlx::query(
            "INSERT INTO sync_queue (id, account_id, action_type, payload, status, last_error,
                                    created_at, updated_at)
             VALUES ('other', 'a', 'send_message',
                     '{\"input\":{\"reply_to_message_id\":\"m\"}}', 'failed', '550 rejected',
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), '')",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Nothing of this attempt was enqueued: a draft, whatever else is queued.
        let outcome = settle_unsent(&pool, &queue, &plan, None, "t".into())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            ReplyOutcome::SavedAsDraft {
                thread_id: "t".into()
            }
        );
        assert_eq!(satchel_core::drafts::list(&pool).await.unwrap().len(), 1);

        // This attempt was enqueued and then rejected for good.
        let outcome = settle_unsent(&pool, &queue, &plan, Some("q-1".into()), "t".into())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            ReplyOutcome::InOutbox {
                thread_id: "t".into()
            }
        );
        assert_eq!(
            satchel_core::drafts::list(&pool).await.unwrap().len(),
            1,
            "no new draft"
        );
    }

    #[tokio::test]
    async fn the_composer_reply_targets_the_announced_message_or_the_chat() {
        use crate::commands::notification_navigation::NotificationAction;
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let target = reply_target(&pool, &binding("m")).await;
        assert_eq!(target.action, NotificationAction::Reply);
        assert_eq!(target.message_id.as_deref(), Some("m"));
        // Not that thread's message, or gone: just open the thread.
        let mut elsewhere = binding("m");
        elsewhere.thread_id = "other".into();
        assert_eq!(
            reply_target(&pool, &elsewhere).await.action,
            NotificationAction::Open
        );
        assert_eq!(reply_target(&pool, &binding("gone")).await.message_id, None);
        let mut wrong_account = binding("m");
        wrong_account.account_id = Some("b".into());
        assert_eq!(
            reply_target(&pool, &wrong_account).await.action,
            NotificationAction::Open
        );
        // A chat goes to the conversation.
        Mail {
            chat: true,
            ..Mail::new("c")
        }
        .insert(&pool)
        .await;
        let chat = reply_target(&pool, &binding("c")).await;
        assert_eq!(
            (chat.action, chat.message_id),
            (NotificationAction::Chat, None)
        );
    }
}
