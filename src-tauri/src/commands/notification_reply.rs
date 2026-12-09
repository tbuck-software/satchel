//! Quick reply typed into a mail notification (macOS
//! `UNTextInputNotificationAction`, Android `RemoteInput`).
//!
//! The text-input Reply is only offered when the banner can send it safely
//! (see [`banner_reply`]); every other banner gets a Reply that opens the
//! composer, without text. A mail reply is queued like a composer send (undo
//! window, the identity's signature); a chat line goes out like one typed in
//! the chat. Both go through the outbox.
//! Typed text never travels through an app event: when the send cannot go out
//! after all, it is saved as a reply draft, or for a chat as a local line the
//! chat composer shows (never uploaded: the chat may be encrypted).

// macOS and Android each call their own half; Linux only runs the tests.
#![allow(dead_code)]

use satchel_core::db::chats::{ChatRepository, ChatThread};
use satchel_core::drafts::DraftInput;
use sqlx::SqlitePool;
use tauri::AppHandle;

use crate::commands::messages::{
    build_send, parse_address_json, send_message_tracked, OutgoingMessageInput, SendMode,
};
use satchel_core::sync::errors::SyncResult;
use satchel_core::sync::queue::QueuedAction;
use satchel_core::sync::worker::DrainOutcome;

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
    /// The banner was a chat's, which still counts when the message is gone.
    pub chat: bool,
    /// The banner promised an encrypted chat line.
    pub encrypted: bool,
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
    /// The same, for a chat line.
    DirectChat,
    /// A chat line that has to go out encrypted.
    DirectEncryptedChat,
    /// Opens the reply composer.
    Composer,
    /// Opens the chat, never the mail composer.
    ChatComposer,
    /// No Reply: the sender cannot be answered (feeds, webhooks).
    Unavailable,
}

impl BannerReply {
    /// The value `SatchelNotifications.showMail` reads.
    pub fn as_android(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::DirectChat => "chat",
            Self::DirectEncryptedChat => "chat_encrypted",
            Self::Composer => "composer",
            Self::ChatComposer => "chat_composer",
            Self::Unavailable => "none",
        }
    }

    pub fn is_chat(self) -> bool {
        matches!(
            self,
            Self::DirectChat | Self::DirectEncryptedChat | Self::ChatComposer
        )
    }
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
/// empty and the headers were seen (`provider_size` set at ingest, stored
/// headers, or `list_headers_seen`), and there is no List-Unsubscribe.
/// Everything else, including mail from before the column, is `Unknown`.
pub(crate) async fn message_list_status(
    pool: &SqlitePool,
    message_id: &str,
) -> Result<ListStatus, String> {
    let (list_id, unsubscribe, headers, provider_size, headers_seen, provider): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT list_id, list_unsubscribe, raw_headers, provider_size, list_headers_seen,
                (SELECT provider FROM accounts WHERE accounts.id = messages.account_id)
         FROM messages WHERE id = ?",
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
    } else if headers_seen == Some(1)
        // Graph names one sender and may omit the headers, so for Outlook only
        // seen headers say whether this is a list, a chat or several senders.
        || (provider.as_deref() != Some("outlook")
            && (provider_size.is_some() || headers.is_some()))
    {
        ListStatus::NotList
    } else {
        ListStatus::Unknown
    })
}

/// A banner is not worth waiting longer than this for.
const LIST_HEADER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Graph's delta can leave the headers out, which would keep every Outlook
/// banner on the composer. Fetch them for the message about to be announced.
/// A failure leaves the message unresolved. `true` when Graph was asked.
pub(crate) async fn fill_outlook_list_headers(pool: &SqlitePool, message_id: &str) -> bool {
    let mut asked = false;
    let filled = tokio::time::timeout(
        LIST_HEADER_TIMEOUT,
        fill_list_headers_with(
            pool,
            message_id,
            &mut asked,
            |account_id, config, remote_id| async move {
                let config = crate::utils::oauth::refresh_account_config(
                    pool,
                    &account_id,
                    "outlook",
                    &config,
                )
                .await
                .map_err(|error| error.to_string())?;
                crate::providers::outlook::OutlookProvider::from_account_config(&config)
                    .fetch_announcement_headers(&remote_id)
                    .await
                    .map_err(|error| error.to_string())
            },
        ),
    )
    .await;
    match filled {
        Ok(Err(error)) => tracing::warn!(target: "notify", "list header lookup: {error}"),
        Err(_) => tracing::warn!(target: "notify", "list header lookup timed out"),
        Ok(Ok(())) => {}
    }
    asked
}

async fn fill_list_headers_with<F, Fut>(
    pool: &SqlitePool,
    message_id: &str,
    asked: &mut bool,
    fetch: F,
) -> Result<(), String>
where
    F: FnOnce(String, String, String) -> Fut,
    Fut: std::future::Future<
        Output = Result<Option<crate::providers::outlook::AnnouncementHeaders>, String>,
    >,
{
    let target: Option<LookupTarget> = sqlx::query_as(
        "SELECT a.id AS account_id, a.config, m.remote_id, m.from_address, m.date,
                m.received_at, COALESCE(f.folder_type, '') AS folder_type,
                COALESCE(m.is_draft, 0) = 0
                  AND LOWER(TRIM(m.from_address)) <> LOWER(TRIM(a.email)) AS from_a_peer
         FROM messages m JOIN accounts a ON a.id = m.account_id
         LEFT JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND a.provider = 'outlook' AND a.kind = 'email'
           AND m.remote_id IS NOT NULL AND m.list_id IS NULL AND m.list_headers_seen IS NULL",
    )
    .bind(message_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load list header target: {error}"))?;
    let Some(target) = target else {
        return Ok(());
    };
    *asked = true;
    let fetched = fetch(
        target.account_id.clone(),
        target.config.clone(),
        target.remote_id.clone(),
    )
    .await?;
    let Some(found) = fetched else {
        return Ok(());
    };
    let chat = found.chat.as_ref();
    let store = |error: sqlx::Error| format!("store list headers: {error}");
    // One transaction: the headers count as seen only once their key is in.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(store)?;
    sqlx::query(
        "UPDATE messages SET list_headers_seen = 1, list_id = ?,
                list_unsubscribe = COALESCE(?, list_unsubscribe),
                provider_size = COALESCE(?, provider_size),
                from_mailbox_count = ?,
                chat_version = COALESCE(?, chat_version),
                chat_group_id = COALESCE(?, chat_group_id),
                chat_group_name = COALESCE(?, chat_group_name)
         WHERE id = ?",
    )
    .bind(found.list_id)
    .bind(found.list_unsubscribe)
    .bind(found.size)
    .bind(found.from_mailbox_count)
    .bind(chat.map(|chat| chat.version.as_str()))
    .bind(chat.and_then(|chat| chat.group_id.as_deref()))
    .bind(chat.and_then(|chat| chat.group_name.as_deref()))
    .bind(message_id)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    if target.from_a_peer {
        crate::sync::message_ingest::apply_autocrypt_header(
            &mut tx,
            &target.account_id,
            &target.folder_type,
            crate::sync::message_ingest::AutocryptSource {
                from_address: &target.from_address,
                auth_dmarc: found.auth_dmarc.as_deref(),
                eligible: found.autocrypt_eligible,
                headers: &found.autocrypt_headers,
                date: &target.date,
                received_at: target.received_at.as_deref(),
            },
        )
        .await?;
    }
    tx.commit().await.map_err(store)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct LookupTarget {
    account_id: String,
    config: String,
    remote_id: String,
    from_address: String,
    date: String,
    received_at: Option<String>,
    folder_type: String,
    /// Incoming from someone else: its key may be kept.
    from_a_peer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Safety {
    NotEmail,
    /// Email, but not answerable straight from a banner.
    Unsafe,
    Safe,
}

/// Where a chat's encryption keys are: the running app, which may hold an
/// unlocked one, or Android's background worker, which never does.
#[derive(Clone, Copy)]
pub(crate) enum KeyHost<'a> {
    App(&'a AppHandle, &'a crate::AppState),
    Headless(&'a std::path::Path),
    #[cfg(test)]
    Fake {
        encrypts: bool,
        unlocked: bool,
    },
}

struct Resolved {
    account_id: String,
    thread_id: String,
    subject: String,
    /// The composer's default target, when there is a real one; for a chat,
    /// its one other member.
    target: Option<String>,
    safety: Safety,
    /// The thread is a chat; with `Safe`, the reply goes out as a chat line.
    chat: bool,
    chat_send: Option<ChatSend>,
}

struct ChatSend {
    chat: ChatThread,
    encrypts: bool,
}

#[derive(sqlx::FromRow)]
struct TargetRow {
    account_id: String,
    thread_id: Option<String>,
    subject: Option<String>,
    from_address: String,
    reply_to: Option<String>,
    from_mailbox_count: Option<i64>,
    chat_version: Option<String>,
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

/// Whether the next message in `chat` would be encrypted, and whether it
/// could be signed without asking for a passphrase.
async fn chat_encryption(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    chat: &ChatThread,
) -> Result<(bool, bool), String> {
    let own_key = match keys {
        KeyHost::App(app, _) => {
            crate::commands::pgp::own_private_key_for(pool, app, &chat.own_address).await?
        }
        KeyHost::Headless(profile) => {
            crate::commands::pgp::own_private_key_in(pool, profile, &chat.own_address).await?
        }
        #[cfg(test)]
        KeyHost::Fake { encrypts, unlocked } => return Ok((encrypts, unlocked)),
    };
    let plan = crate::commands::chats::chat_encryption_plan_for(
        pool,
        own_key,
        &chat.account_id,
        &chat.recipients,
    )
    .await?;
    let unlocked = match (keys, plan.own_key.as_ref()) {
        (KeyHost::App(_, state), Some((key_id, _))) => {
            crate::commands::pgp::key_is_unlocked(state, key_id).await
        }
        _ => false,
    };
    Ok((plan.encrypts(), unlocked))
}

/// Identity only decides membership; what is bound and sent to is the
/// spelling the member wrote from.
fn sole_member_is(chat: &ChatThread, from: &str) -> bool {
    use satchel_core::utils::mailbox::normalized_mailbox;
    matches!(chat.recipients.as_slice(), [only]
        if normalized_mailbox(from).is_some_and(|from| normalized_mailbox(only) == Some(from)))
}

/// The chat rules on top of the mail ones: Chats is on, the chat needs no
/// confirmation, it is one person who is the sender, and the line can go out
/// as protected as the chat was. A group is not answered from a banner, which
/// cannot show who would receive it.
async fn safe_chat(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    chat: ChatThread,
    message_id: &str,
    from: &str,
) -> Result<Option<ChatSend>, String> {
    let peer_wrote_it = chat.group_id.is_none()
        && sole_member_is(&chat, from)
        && !chat.untrusted_message_ids.iter().any(|id| id == message_id);
    if !peer_wrote_it || chat.first_reply || chat.recipients_changed {
        return Ok(None);
    }
    let (encrypts, unlocked) = chat_encryption(pool, keys, &chat).await?;
    // The same checks `send_chat_message` makes, with nothing confirmed.
    if (chat.encrypted_before && !encrypts)
        || crate::commands::chats::signing_decision(encrypts, unlocked, false).is_err()
    {
        return Ok(None);
    }
    Ok(Some(ChatSend { chat, encrypts }))
}

async fn resolve(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    message_id: &str,
) -> Result<Resolved, String> {
    let row = sqlx::query_as::<_, TargetRow>(
        "SELECT account_id, thread_id, subject, from_address, reply_to, from_mailbox_count,
                chat_version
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
        chat: false,
        chat_send: None,
    };

    let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM accounts WHERE id = ?")
        .bind(&row.account_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load account kind: {error}"))?;
    if kind.as_deref() != Some("email") {
        return Ok(resolved(None, Safety::NotEmail));
    }
    let mut conn = pool
        .acquire()
        .await
        .map_err(|error| format!("reply connection: {error}"))?;
    let chat = satchel_core::db::chats::holds_chat(&mut conn, &thread_id)
        .await
        .map_err(|error| format!("chat lookup: {error}"))?;
    let chats_on = satchel_core::db::labs::is_enabled_in(&mut *conn, satchel_core::db::labs::CHATS)
        .await
        .map_err(|error| format!("labs lookup: {error}"))?;
    drop(conn);
    // With Chats off, a chat is neither answered as one nor as plain mail.
    if chat && !chats_on {
        return Ok(Resolved {
            chat: true,
            ..resolved(None, Safety::Unsafe)
        });
    }
    let own = own_addresses(pool).await?;
    let chat_thread = if chat {
        match ChatRepository::new(pool).thread(&thread_id).await {
            Ok(chat) => Some(chat),
            // A thread that cannot be read as a chat gets no recipient.
            Err(error) => {
                tracing::warn!(target: "notify", "chat reply: {error}");
                None
            }
        }
    } else {
        None
    };
    let target = if chat {
        chat_thread
            .as_ref()
            .filter(|chat| sole_member_is(chat, &row.from_address))
            .map(|_| row.from_address.trim().to_string())
    } else {
        let reply_to = parse_address_json(row.reply_to.clone()).into_iter().next();
        pick_target(reply_to.as_deref(), &row.from_address, &own)
            .filter(|address| !is_placeholder(address))
    };
    // The sender is checked on its own, whatever the reply target is: our own
    // alias with an external Reply-To, or a From without a mailbox, is not a
    // person the banner may answer.
    let safe = target.is_some()
        // Providers keep only the first From address: it must have been the only one.
        && row.from_mailbox_count == Some(1)
        && is_external_mailbox(&row.from_address, &own)
        && message_list_status(pool, message_id).await? == ListStatus::NotList;
    // Plain mail inside a chat is not answered inline either.
    let chat_send = match chat_thread {
        Some(thread) if safe && row.chat_version.is_some() => {
            safe_chat(pool, keys, thread, message_id, &row.from_address).await?
        }
        _ => None,
    };
    let safe = safe && (!chat || chat_send.is_some());
    Ok(Resolved {
        chat,
        chat_send,
        ..resolved(target, if safe { Safety::Safe } else { Safety::Unsafe })
    })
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

/// [`banner_reply`] for a banner about to be posted, after looking up what
/// the provider left out. `lookups` bounds how often a run may ask.
pub(crate) async fn announce_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    message_id: &str,
    lookups: &mut usize,
) -> (BannerReply, Option<String>) {
    if *lookups > 0 && fill_outlook_list_headers(pool, message_id).await {
        *lookups -= 1;
    }
    banner_reply(pool, keys, message_id).await
}

/// Chosen when the banner is posted: text input only where a direct reply is
/// safe. An unreadable message gets the composer, never the text field. The
/// second value is the target the banner promises, for the reply to check.
pub(crate) async fn banner_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    message_id: &str,
) -> (BannerReply, Option<String>) {
    match resolve(pool, keys, message_id).await {
        Ok(resolved) => match resolved.safety {
            Safety::Safe => (
                match resolved.chat_send {
                    Some(ChatSend { encrypts: true, .. }) => BannerReply::DirectEncryptedChat,
                    Some(_) => BannerReply::DirectChat,
                    None => BannerReply::Direct,
                },
                resolved.target.as_deref().map(normalize_target),
            ),
            Safety::NotEmail => (BannerReply::Unavailable, None),
            Safety::Unsafe if resolved.chat => (BannerReply::ChatComposer, None),
            Safety::Unsafe => (BannerReply::Composer, None),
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
    /// Composer (signature, undo window) for mail, immediate for a chat line.
    pub mode: SendMode,
    pub draft: Box<DraftInput>,
    /// Set for a chat: kept instead of `draft`, and never uploaded.
    pub chat_draft: Option<ChatDraft>,
}

/// A chat line that did not go out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatDraft {
    pub account_id: String,
    pub thread_id: String,
    pub peer: String,
    pub body: String,
}

/// What keeps the text of a reply that is not sent.
pub(crate) enum Unsent {
    Mail(Box<DraftInput>),
    Chat(ChatDraft),
}

impl ReplyPlan {
    pub fn unsent(&self) -> Unsent {
        match &self.chat_draft {
            Some(chat) => Unsent::Chat(chat.clone()),
            None => Unsent::Mail(self.draft.clone()),
        }
    }
}

pub(crate) async fn plan_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    binding: &ReplyBinding,
    text: &str,
    empty_subject: &str,
) -> Result<ReplyPlan, String> {
    let body = text.trim().to_string();
    if body.is_empty() {
        return Err("reply is empty".into());
    }
    let resolved = resolve(pool, keys, &binding.message_id).await?;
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
        "signature_variant": if resolved.chat { "none" } else { "auto" },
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
    // The banner promised a kind of reply and how protected it is. What would
    // now leave as something else is kept instead.
    let as_promised = binding.chat == resolved.chat
        && (!binding.encrypted || resolved.chat_send.as_ref().is_some_and(|c| c.encrypts));
    let mode = match resolved.chat_send {
        Some(_) => SendMode::Immediate,
        None => SendMode::Composer,
    };
    let chat_draft = (resolved.chat || binding.chat).then(|| ChatDraft {
        account_id: resolved.account_id.clone(),
        thread_id: resolved.thread_id.clone(),
        peer: promised
            .map(str::to_string)
            .or_else(|| resolved.target.clone())
            .unwrap_or_default(),
        body: body.clone(),
    });
    let send = match (resolved.safety, resolved.target) {
        (Safety::Safe, Some(_)) if !target_changed && as_promised => {
            Some(Box::new(match resolved.chat_send {
                Some(ChatSend { chat, encrypts }) => OutgoingMessageInput {
                    // The spelling the banner promised, not the member list's.
                    to: vec![promised.unwrap_or_default().to_string()],
                    ..crate::commands::chats::chat_reply_input(&chat, &body, false, encrypts)
                },
                None => OutgoingMessageInput {
                    // Exactly the spelling the banner promised.
                    to: vec![promised.unwrap_or_default().to_string()],
                    subject,
                    body,
                    thread_id: Some(resolved.thread_id),
                    reply_to_message_id: Some(binding.message_id.clone()),
                    // The identity's signature, chosen the way the composer does.
                    signature_variant: Some("auto".into()),
                    ..Default::default()
                },
            }))
        }
        _ => None,
    };
    Ok(ReplyPlan {
        account_id: resolved.account_id,
        send,
        mode,
        draft: Box::new(draft),
        chat_draft,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplyOutcome {
    Queued {
        thread_id: String,
    },
    SavedAsDraft {
        thread_id: String,
        /// Kept for the chat composer rather than in the drafts.
        chat: bool,
    },
    /// The send was enqueued and then failed; the Outbox item is the copy.
    InOutbox {
        thread_id: String,
    },
    /// It may have gone out: Sent has to be checked before sending again.
    DeliveryUnknown {
        thread_id: String,
    },
}

/// Marks a reply claim that holds a draft instead of a queue id.
const DRAFT_CLAIM: &str = "draft:";
/// The same, after Undo on the banner.
const UNDONE_CLAIM: &str = "undone:";

/// Store the text of a reply that is not sent. With `reply_id` (Android), the
/// claim and the text are one transaction, so a rerun cannot send it after all.
pub(crate) async fn keep_unsent(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    unsent: &Unsent,
    reply_id: Option<&str>,
) -> Result<(), String> {
    let key = reply_id.map(claim_key);
    match unsent {
        Unsent::Mail(draft) => match (reply_id, key) {
            (Some(id), Some(key)) => {
                let mut draft = draft.clone();
                let draft_id = format!("draft-reply-{id}");
                draft.id = Some(draft_id.clone());
                let claim = format!("{DRAFT_CLAIM}{draft_id}");
                satchel_core::drafts::save_once(pool, queue, &draft, &key, &claim)
                    .await
                    .map_err(|error| format!("save reply draft: {error:?}"))?;
            }
            _ => {
                satchel_core::drafts::save(pool, queue, draft)
                    .await
                    .map_err(|error| format!("save reply draft: {error:?}"))?;
            }
        },
        Unsent::Chat(chat) => {
            let id = match reply_id {
                Some(id) => id.to_string(),
                None => uuid::Uuid::new_v4().to_string(),
            };
            let store = |error: sqlx::Error| format!("keep chat reply: {error}");
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(store)?;
            if let Some(key) = key {
                let claimed = sqlx::query(
                    "INSERT OR IGNORE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)",
                )
                .bind(key)
                .bind(format!("{DRAFT_CLAIM}{id}"))
                .bind(chrono::Utc::now().to_rfc3339())
                .execute(&mut *tx)
                .await
                .map_err(store)?;
                if claimed.rows_affected() == 0 {
                    return Ok(());
                }
            }
            satchel_core::db::chats::keep_reply_draft(
                &mut tx,
                &id,
                &chat.account_id,
                &chat.thread_id,
                &chat.peer,
                &chat.body,
            )
            .await
            .map_err(store)?;
            tx.commit().await.map_err(store)?;
        }
    }
    Ok(())
}

/// What keeps the text when no plan could be made at all.
pub(crate) async fn fallback_unsent(
    pool: &SqlitePool,
    binding: &ReplyBinding,
    text: &str,
    empty_subject: &str,
) -> Result<Unsent, String> {
    let draft = fallback_draft(pool, binding, text, empty_subject).await?;
    let mut conn = pool
        .acquire()
        .await
        .map_err(|error| format!("chat lookup: {error}"))?;
    let chat = binding.chat
        || satchel_core::db::chats::holds_chat(&mut conn, &binding.thread_id)
            .await
            .map_err(|error| format!("chat lookup: {error}"))?;
    Ok(if chat {
        Unsent::Chat(ChatDraft {
            account_id: draft.account_id.clone(),
            thread_id: binding.thread_id.clone(),
            peer: binding.target.clone().unwrap_or_default(),
            body: draft.body.clone(),
        })
    } else {
        Unsent::Mail(draft)
    })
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
    if let Some(queued_id) = enqueued {
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM sync_queue WHERE id = ?")
                .bind(queued_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| format!("load queued reply: {error}"))?;
        return Ok(match status.as_deref() {
            Some("delivery_unknown") => ReplyOutcome::DeliveryUnknown { thread_id },
            _ => ReplyOutcome::InOutbox { thread_id },
        });
    }
    keep_unsent(pool, queue, &plan.unsent(), None).await?;
    Ok(ReplyOutcome::SavedAsDraft {
        thread_id,
        chat: plan.chat_draft.is_some(),
    })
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
    let keys = KeyHost::App(app, state);
    let plan = match plan_reply(pool, keys, binding, text, &empty_subject).await {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(target: "notify", "quick reply has no plan: {error}");
            let unsent = fallback_unsent(pool, binding, text, &empty_subject).await?;
            let chat = matches!(unsent, Unsent::Chat(_));
            keep_unsent(pool, &state.queue, &unsent, None).await?;
            let _ = app.emit("drafts:changed", ());
            return Ok(ReplyOutcome::SavedAsDraft { thread_id, chat });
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
            plan.mode,
            None,
            &mut enqueued,
        )
        .await
        {
            // An immediate chat send can end without knowing: the Outbox says.
            Ok(sent) if sent.status == "delivery_unknown" => {
                return Ok(ReplyOutcome::DeliveryUnknown { thread_id })
            }
            Ok(_) => return Ok(ReplyOutcome::Queued { thread_id }),
            Err(error) => {
                tracing::warn!(target: "notify", "quick reply not queued: {}", error.encoded());
            }
        }
        let outcome = settle_unsent(pool, &state.queue, &plan, enqueued, thread_id).await?;
        let _ = app.emit("drafts:changed", ());
        return Ok(outcome);
    }
    keep_unsent(pool, &state.queue, &plan.unsent(), None).await?;
    let _ = app.emit("drafts:changed", ());
    Ok(ReplyOutcome::SavedAsDraft {
        thread_id,
        chat: plan.chat_draft.is_some(),
    })
}

/// A reply Android's background worker holds until it is stored here.
pub(crate) struct HeadlessReply {
    /// Made when the text was submitted; a rerun with it never sends twice.
    pub reply_id: String,
    pub binding: ReplyBinding,
    pub text: String,
    pub empty_subject: String,
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(
    tag = "status",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(crate) enum HeadlessOutcome {
    /// In the outbox, not sent yet; Undo works for this long.
    Queued {
        undo_seconds: u64,
    },
    Sent,
    /// Not safe to send: the text is kept.
    Draft,
    /// Undone from the banner: the text is a draft.
    Undone,
    /// The Outbox item needs the user.
    Outbox,
    /// It may have gone out: Sent has to be checked before sending again.
    DeliveryUnknown,
    /// Queued but not out yet; running again tries again.
    Pending {
        error: String,
    },
}

fn claim_key(reply_id: &str) -> String {
    format!("notification_reply:{reply_id}")
}

fn checked_key(reply_id: &str) -> Result<String, String> {
    let valid = !reply_id.is_empty()
        && reply_id.len() <= 64
        && reply_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid
        .then(|| claim_key(reply_id))
        .ok_or_else(|| "invalid reply identity".to_string())
}

async fn reply_claim(pool: &SqlitePool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load reply claim: {error}"))
}

/// What the claim says happened to the reply.
enum Claimed {
    Send(String),
    Kept(HeadlessOutcome),
}

fn claimed(value: String) -> Claimed {
    if value.starts_with(DRAFT_CLAIM) {
        Claimed::Kept(HeadlessOutcome::Draft)
    } else if value.starts_with(UNDONE_CLAIM) {
        Claimed::Kept(HeadlessOutcome::Undone)
    } else {
        Claimed::Send(value)
    }
}

/// Plan the reply and put it in the outbox or keep its text, once.
async fn claim_headless_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    queue: &satchel_core::sync::queue::SyncQueue,
    reply: &HeadlessReply,
) -> Result<Claimed, String> {
    let key = checked_key(&reply.reply_id)?;
    if let Some(value) = reply_claim(pool, &key).await? {
        return Ok(claimed(value));
    }
    let planned = plan_reply(
        pool,
        keys,
        &reply.binding,
        &reply.text,
        &reply.empty_subject,
    )
    .await;
    let unsent = match planned {
        Ok(plan) => {
            let unsent = plan.unsent();
            if let Some(input) = plan.send {
                match build_send(pool, &plan.account_id, *input, plan.mode).await {
                    Ok(built) => {
                        let mut action = built.action;
                        // The app's worker leaves these rows to this process
                        // until its lease on them runs out.
                        action.id = format!("notification:reply:{}", reply.reply_id);
                        // An unscheduled send is born `sending` for its caller;
                        // here it is claimed like any queued row.
                        if action.status == "sending" {
                            action.status = "pending".into();
                        }
                        match satchel_core::drafts::enqueue_send_once(pool, queue, &action, &key)
                            .await
                        {
                            Ok(_) => {
                                let value = reply_claim(pool, &key)
                                    .await?
                                    .ok_or_else(|| "reply claim is gone".to_string())?;
                                return Ok(claimed(value));
                            }
                            Err(error) => {
                                tracing::warn!(target: "notify", "quick reply not queued: {error:?}");
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(target: "notify", "quick reply refused: {}", error.encoded());
                    }
                }
            }
            unsent
        }
        Err(error) => {
            tracing::warn!(target: "notify", "quick reply has no plan: {error}");
            fallback_unsent(pool, &reply.binding, &reply.text, &reply.empty_subject).await?
        }
    };
    keep_unsent(pool, queue, &unsent, Some(&reply.reply_id)).await?;
    Ok(Claimed::Kept(HeadlessOutcome::Draft))
}

/// The first half of [`deliver_headless_reply`], so the banner can offer Undo
/// before the send is waited for.
pub(crate) async fn queue_headless_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    queue: &satchel_core::sync::queue::SyncQueue,
    reply: &HeadlessReply,
) -> Result<HeadlessOutcome, String> {
    Ok(
        match claim_headless_reply(pool, keys, queue, reply).await? {
            Claimed::Kept(outcome) => outcome,
            Claimed::Send(queued_id) => HeadlessOutcome::Queued {
                undo_seconds: undo_wait(pool, &queued_id).await?.as_secs_f64().ceil() as u64,
            },
        },
    )
}

/// [`deliver_reply`] without an app: the same plan, the same send checks and
/// the same outbox, run here. `execute` performs the queued send.
pub(crate) async fn deliver_headless_reply(
    pool: &SqlitePool,
    keys: KeyHost<'_>,
    queue: &satchel_core::sync::queue::SyncQueue,
    reply: &HeadlessReply,
    mut execute: impl AsyncFnMut(&QueuedAction) -> SyncResult<()>,
) -> Result<HeadlessOutcome, String> {
    match claim_headless_reply(pool, keys, queue, reply).await? {
        Claimed::Kept(outcome) => Ok(outcome),
        Claimed::Send(queued_id) => {
            run_queued_reply(pool, queue, &reply.reply_id, queued_id, &mut execute).await
        }
    }
}

/// Take back a reply whose send has not started.
pub(crate) async fn undo_headless_reply(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    reply_id: &str,
) -> Result<bool, String> {
    let key = checked_key(reply_id)?;
    satchel_core::drafts::undo_claimed_send(pool, queue, &key, UNDONE_CLAIM)
        .await
        .map_err(|error| format!("undo reply: {error:?}"))
}

/// The worker removed its copy of the text: nothing can run this reply again.
pub(crate) async fn acknowledge_headless_reply(
    pool: &SqlitePool,
    reply_id: &str,
) -> Result<(), String> {
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(checked_key(reply_id)?)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|error| format!("clear reply claim: {error}"))
}

/// How long the queued row's undo window still lasts.
async fn undo_wait(pool: &SqlitePool, queued_id: &str) -> Result<std::time::Duration, String> {
    let due: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT scheduled_for FROM sync_queue WHERE id = ?",
    )
    .bind(queued_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load queued reply: {error}"))?
    .flatten();
    let wait = due
        .and_then(|due| chrono::DateTime::parse_from_rfc3339(&due).ok())
        .and_then(|due| {
            (due.with_timezone(&chrono::Utc) - chrono::Utc::now())
                .to_std()
                .ok()
        });
    // The Undo Send setting allows at most a minute.
    Ok(wait
        .unwrap_or_default()
        .min(std::time::Duration::from_secs(61)))
}

/// Send the queued row once its undo window is over.
async fn run_queued_reply(
    pool: &SqlitePool,
    queue: &satchel_core::sync::queue::SyncQueue,
    reply_id: &str,
    queued_id: String,
    execute: &mut impl AsyncFnMut(&QueuedAction) -> SyncResult<()>,
) -> Result<HeadlessOutcome, String> {
    tokio::time::sleep(undo_wait(pool, &queued_id).await?).await;
    let drained = satchel_core::sync::worker::drain_actions(
        pool,
        queue,
        std::slice::from_ref(&queued_id),
        async |action: &QueuedAction| execute(action).await,
    )
    .await?;
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM sync_queue WHERE id = ?")
        .bind(&queued_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load queued reply: {error}"))?;
    if status.is_none() {
        if let Some(Claimed::Kept(outcome)) =
            reply_claim(pool, &claim_key(reply_id)).await?.map(claimed)
        {
            return Ok(outcome);
        }
    }
    Ok(match (status.as_deref(), drained) {
        (Some("delivery_unknown"), _) => HeadlessOutcome::DeliveryUnknown,
        (Some("failed"), _) => HeadlessOutcome::Outbox,
        (_, DrainOutcome::Pending { error }) => HeadlessOutcome::Pending { error },
        // Gone (sent, or discarded in the app) or delivered but not recorded.
        _ => HeadlessOutcome::Sent,
    })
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
    let chat = binding.chat
        || satchel_core::db::chats::holds_chat(&mut conn, &binding.thread_id)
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
            chat: false,
            encrypted: false,
        }
    }

    /// No app and no keys: what Android's worker sees.
    fn keys() -> KeyHost<'static> {
        KeyHost::Headless(std::path::Path::new("unused"))
    }

    async fn banner(pool: &SqlitePool, id: &str) -> (BannerReply, Option<String>) {
        banner_reply(pool, keys(), id).await
    }

    /// The banner as it was posted: it promised the target resolved then.
    async fn posted(pool: &SqlitePool, id: &str) -> ReplyBinding {
        let (reply, target) = banner(pool, id).await;
        ReplyBinding {
            target,
            chat: reply.is_chat(),
            encrypted: reply == BannerReply::DirectEncryptedChat,
            ..binding(id)
        }
    }

    async fn save_reply_draft(
        pool: &SqlitePool,
        queue: &satchel_core::sync::queue::SyncQueue,
        draft: &DraftInput,
    ) -> Result<String, String> {
        satchel_core::drafts::save(pool, queue, draft)
            .await
            .map(|(saved, _)| saved.id)
            .map_err(|error| format!("save reply draft: {error:?}"))
    }

    async fn plan(pool: &SqlitePool, id: &str, text: &str) -> Result<ReplyPlan, String> {
        plan_reply(pool, keys(), &posted(pool, id).await, text, "Reply").await
    }

    fn sent(plan: ReplyPlan) -> OutgoingMessageInput {
        *plan.send.expect("expected a direct send")
    }

    async fn mode(pool: &SqlitePool, mail: Mail<'_>) -> BannerReply {
        mail.insert(pool).await;
        banner(pool, mail.id).await.0
    }

    #[tokio::test]
    async fn only_a_known_person_to_person_mail_gets_the_text_field() {
        let pool = pool().await;
        assert_eq!(mode(&pool, Mail::new("ok")).await, BannerReply::Direct);
        // Chat: the chat composer, never a text field. Its thread is a chat.
        let chat = Mail {
            chat: true,
            ..Mail::new("chat")
        };
        assert_eq!(
            mode(&self::pool().await, chat).await,
            BannerReply::ChatComposer
        );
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
        assert_eq!(banner(&pool, "gone").await.0, BannerReply::Composer);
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
    async fn outlook_mail_gets_the_text_field_once_its_headers_were_seen() {
        use crate::providers::outlook::AnnouncementHeaders;
        let pool = pool().await;
        sqlx::query("UPDATE accounts SET provider = 'outlook' WHERE id = 'a'")
            .execute(&pool)
            .await
            .unwrap();
        // As Graph ingest leaves it without headers. The last one carries the
        // sender count an earlier build wrote without having seen them.
        for (id, from_count) in [
            ("seen", Some(1)),
            ("plain", None),
            ("list", None),
            ("silent", Some(1)),
            ("several", Some(1)),
            ("chat", None),
        ] {
            Mail {
                headers: None,
                from_count,
                ..Mail::new(id)
            }
            .insert(&pool)
            .await;
        }
        sqlx::query("UPDATE messages SET remote_id = id, thread_id = id")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET list_headers_seen = 1 WHERE id = 'seen'")
            .execute(&pool)
            .await
            .unwrap();
        // Headers from ingest: no lookup is made, none counts against a run.
        let mut asked = false;
        fill_list_headers_with(&pool, "seen", &mut asked, |_, _, _| async {
            panic!("no lookup")
        })
        .await
        .unwrap();
        assert!(!asked);
        let headers = AnnouncementHeaders {
            from_mailbox_count: Some(1),
            ..Default::default()
        };
        for (id, found) in [
            ("plain", Some(headers.clone())),
            (
                "list",
                Some(AnnouncementHeaders {
                    list_id: Some("dev.x.test".into()),
                    ..headers.clone()
                }),
            ),
            ("silent", None),
            (
                "several",
                Some(AnnouncementHeaders {
                    from_mailbox_count: Some(2),
                    ..headers.clone()
                }),
            ),
            (
                "chat",
                Some(AnnouncementHeaders {
                    chat: Some(satchel_core::chat::ChatHeaders {
                        version: "1.0".into(),
                        group_id: None,
                        group_name: None,
                    }),
                    ..headers.clone()
                }),
            ),
        ] {
            let mut asked = false;
            fill_list_headers_with(&pool, id, &mut asked, |_, _, remote| async move {
                assert_eq!(remote, id);
                Ok(found)
            })
            .await
            .unwrap();
            assert!(asked, "{id}");
        }
        for (id, want) in [
            ("seen", BannerReply::Direct),
            ("plain", BannerReply::Direct),
            ("list", BannerReply::Composer),
            ("silent", BannerReply::Composer),
            ("several", BannerReply::Composer),
            // A chat now, and Chats is off.
            ("chat", BannerReply::ChatComposer),
        ] {
            assert_eq!(banner(&pool, id).await.0, want, "{id}");
        }
    }

    /// A one-to-one chat the user has already answered, ending in `id`.
    async fn answered_chat(pool: &SqlitePool, id: &str) {
        satchel_core::db::labs::LabsRepository::new(pool)
            .set(satchel_core::db::labs::CHATS, true)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO threads (id, account_id, subject, last_message_date,
                 message_count, unread_count, workflow_state, created_at, updated_at)
             VALUES ('t', 'a', 'Lunch', '', 2, 1, 'inbox', '', '')",
        )
        .execute(pool)
        .await
        .unwrap();
        chat_line(pool, "mine", "me@example.test", "boss@example.test", 1).await;
        chat_line(pool, id, "boss@example.test", "me@example.test", 2).await;
    }

    async fn chat_line(pool: &SqlitePool, id: &str, from: &str, to: &str, minute: u8) {
        Mail {
            from,
            chat: true,
            headers: Some("Subject: s"),
            ..Mail::new(id)
        }
        .insert(pool)
        .await;
        sqlx::query(
            "UPDATE messages SET to_addresses = ?, is_sent = ?, received_at = ? WHERE id = ?",
        )
        .bind(format!("[\"{to}\"]"))
        .bind(from == "me@example.test")
        .bind(format!("2026-01-01T10:{minute:02}:00Z"))
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_answered_one_to_one_chat_is_answered_inline() {
        let pool = pool().await;
        answered_chat(&pool, "m").await;
        assert_eq!(
            banner(&pool, "m").await,
            (BannerReply::DirectChat, Some("boss@example.test".into()))
        );
        let plan = plan(&pool, "m", " on my way \n").await.unwrap();
        assert_eq!(plan.mode, SendMode::Immediate);
        let input = sent(plan);
        assert_eq!(input.to, ["boss@example.test"]);
        assert_eq!(input.body, "on my way");
        assert_eq!(input.from_address.as_deref(), Some("me@example.test"));
        assert_eq!(input.signature_variant, None);
        assert!(!input.chat.expect("a chat line").encryption_required);

        // Chats switched off after the banner: a draft, nothing sent.
        let posted = posted(&pool, "m").await;
        satchel_core::db::labs::LabsRepository::new(&pool)
            .set(satchel_core::db::labs::CHATS, false)
            .await
            .unwrap();
        assert_eq!(banner(&pool, "m").await.0, BannerReply::ChatComposer);
        let plan = plan_reply(&pool, keys(), &posted, "later", "Reply")
            .await
            .unwrap();
        assert!(plan.send.is_none() && plan.draft.to.is_empty());
        assert_eq!(plan.draft.signature_variant.as_deref(), Some("none"));
    }

    #[tokio::test]
    async fn a_chat_that_would_ask_first_is_not_answered_inline() {
        // No reply of the user's yet.
        let first = pool().await;
        answered_chat(&first, "m").await;
        sqlx::query("DELETE FROM messages WHERE id = 'mine'")
            .execute(&first)
            .await
            .unwrap();
        assert_eq!(banner(&first, "m").await.0, BannerReply::ChatComposer);

        // A group: the banner cannot show who would receive the line.
        let group = pool().await;
        answered_chat(&group, "m").await;
        sqlx::query("UPDATE messages SET chat_group_id = 'abcDEF123_-x'")
            .execute(&group)
            .await
            .unwrap();
        assert_eq!(banner(&group, "m").await.0, BannerReply::ChatComposer);

        // Encrypted so far, and the next line could not be.
        let downgrade = pool().await;
        answered_chat(&downgrade, "m").await;
        sqlx::query(
            "UPDATE messages SET trust_metadata = '{\"root_encryption\":true}' WHERE id = 'mine'",
        )
        .execute(&downgrade)
        .await
        .unwrap();
        assert_eq!(banner(&downgrade, "m").await.0, BannerReply::ChatComposer);

        // Someone else writing into a one-to-one chat.
        let stranger = pool().await;
        answered_chat(&stranger, "m").await;
        chat_line(&stranger, "x", "eve@example.test", "me@example.test", 3).await;
        assert_eq!(banner(&stranger, "x").await.0, BannerReply::ChatComposer);
        assert_eq!(banner(&stranger, "m").await.0, BannerReply::DirectChat);

        // The mail rules still apply: two authors, or a mailing list.
        for sql in [
            "UPDATE messages SET from_mailbox_count = 2 WHERE id = 'm'",
            "UPDATE messages SET list_id = 'dev.x.test' WHERE id = 'm'",
        ] {
            let pool = pool().await;
            answered_chat(&pool, "m").await;
            sqlx::query(sql).execute(&pool).await.unwrap();
            assert_eq!(
                banner(&pool, "m").await.0,
                BannerReply::ChatComposer,
                "{sql}"
            );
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
        assert!(plan_reply(&pool, keys(), &wrong_thread, "x", "Reply")
            .await
            .is_err());
        assert!(plan_reply(&pool, keys(), &wrong_account, "x", "Reply")
            .await
            .is_err());
        assert!(plan_reply(&pool, keys(), &old_banner, "x", "Reply")
            .await
            .is_ok());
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
        assert!(plan_reply(&pool, keys(), &feed, "x", "Reply")
            .await
            .is_err());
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
        let empty = plan_reply(&pool, keys(), &posted(&pool, "empty").await, "x", "Antwort")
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
        assert!(plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap()
            .send
            .is_some());
        sqlx::query("UPDATE messages SET reply_to = '[\"other@elsewhere.test\"]' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let changed = plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap();
        assert!(changed.send.is_none());
        assert!(changed.draft.to.is_empty());
        assert_eq!(changed.draft.body, "ok");
        // A banner from before the target travelled promises nothing.
        let old = plan_reply(&pool, keys(), &binding("m"), "ok", "Reply")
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
        let plan = plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap();
        let out = sent(plan);
        assert_eq!(out.to, vec!["Sales@example.test".to_string()]);
        // A different domain case alone is still the same recipient.
        sqlx::query("UPDATE messages SET from_address = 'Sales@EXAMPLE.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap()
            .send
            .is_some());
        sqlx::query("UPDATE messages SET from_address = 'sales@example.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let changed = plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap();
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
        let old = plan_reply(&pool, keys(), &old, "ok", "Reply")
            .await
            .unwrap();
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
                thread_id: "t".into(),
                chat: false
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

        sqlx::query("UPDATE sync_queue SET status = 'delivery_unknown' WHERE id = 'other'")
            .execute(&pool)
            .await
            .unwrap();
        let outcome = settle_unsent(&pool, &queue, &plan, Some("other".into()), "t".into())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            ReplyOutcome::DeliveryUnknown {
                thread_id: "t".into()
            }
        );
    }

    fn headless(id: &str, binding: ReplyBinding) -> HeadlessReply {
        HeadlessReply {
            reply_id: id.into(),
            binding,
            text: "on it".into(),
            empty_subject: "Reply".into(),
        }
    }

    async fn count(pool: &SqlitePool, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    /// The worker may be killed and run again at any point: one send.
    #[tokio::test]
    async fn a_headless_reply_is_sent_once_however_often_it_runs() {
        let pool = pool().await;
        sqlx::query(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_at)
             VALUES ('compose.undo_send_seconds', '1', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let reply = headless("r-1", posted(&pool, "m").await);
        let mut sends = Vec::new();
        for _ in 0..2 {
            let outcome = deliver_headless_reply(&pool, keys(), &queue, &reply, async |action| {
                sends.push((action.id.clone(), action.payload["input"]["to"].clone()));
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(outcome, HeadlessOutcome::Sent);
        }
        assert_eq!(
            sends,
            [(
                "notification:reply:r-1".to_string(),
                serde_json::json!(["boss@example.test"])
            )]
        );
    }

    #[tokio::test]
    async fn a_headless_reply_that_fails_stays_the_same_outbox_item() {
        let pool = pool().await;
        sqlx::query(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_at)
             VALUES ('compose.undo_send_seconds', '0', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let reply = headless("r-2", posted(&pool, "m").await);
        let mut attempts = 0;
        for _ in 0..2 {
            let outcome = deliver_headless_reply(&pool, keys(), &queue, &reply, async |_| {
                attempts += 1;
                Err("network unreachable".to_string().into())
            })
            .await
            .unwrap();
            assert!(
                matches!(outcome, HeadlessOutcome::Pending { .. }),
                "{outcome:?}"
            );
        }
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'send_message'"
            )
            .await,
            1
        );
        // Without an undo window the send is claimed and really attempted.
        assert_eq!(attempts, 1);
    }

    async fn undo_seconds(pool: &SqlitePool, seconds: &str) {
        sqlx::query(
            "INSERT OR REPLACE INTO app_settings (key, value, updated_at)
             VALUES ('compose.undo_send_seconds', ?, '')",
        )
        .bind(seconds)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_immediate_headless_reply_reaches_the_network_once() {
        let pool = pool().await;
        undo_seconds(&pool, "0").await;
        Mail::new("m").insert(&pool).await;
        sqlx::query("UPDATE messages SET thread_id = 'plain' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        answered_chat(&pool, "line").await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let mail = ReplyBinding {
            thread_id: "plain".into(),
            ..posted(&pool, "m").await
        };
        for (id, binding) in [("r-mail", mail), ("r-chat", posted(&pool, "line").await)] {
            let reply = headless(id, binding);
            let mut sends = 0;
            for _ in 0..2 {
                let outcome = deliver_headless_reply(&pool, keys(), &queue, &reply, async |_| {
                    sends += 1;
                    Ok(())
                })
                .await
                .unwrap();
                assert_eq!(outcome, HeadlessOutcome::Sent, "{id}");
            }
            assert_eq!(sends, 1, "{id}");
        }
    }

    /// The worker died after handing the message to the provider.
    #[tokio::test]
    async fn a_started_submission_is_never_sent_again() {
        let pool = pool().await;
        undo_seconds(&pool, "30").await;
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let reply = headless("r-5", posted(&pool, "m").await);
        queue_headless_reply(&pool, keys(), &queue, &reply)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE sync_queue SET status = 'sending', scheduled_for = NULL,
                    submission_started_at = '2026-01-01T00:00:00Z', updated_at_ms = 0,
                    sending_session = 'dead' WHERE id = 'notification:reply:r-5'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let outcome = deliver_headless_reply(&pool, keys(), &queue, &reply, async |_| {
            panic!("the provider may already have it")
        })
        .await
        .unwrap();
        assert_eq!(outcome, HeadlessOutcome::DeliveryUnknown);
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE status = 'delivery_unknown'"
            )
            .await,
            1
        );
    }

    #[tokio::test]
    async fn undo_on_the_banner_keeps_a_draft_and_sends_nothing() {
        let pool = pool().await;
        undo_seconds(&pool, "30").await;
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let reply = headless("r-6", posted(&pool, "m").await);
        assert_eq!(
            queue_headless_reply(&pool, keys(), &queue, &reply)
                .await
                .unwrap(),
            HeadlessOutcome::Queued { undo_seconds: 30 }
        );
        assert!(undo_headless_reply(&pool, &queue, "r-6").await.unwrap());
        assert!(!undo_headless_reply(&pool, &queue, "r-6").await.unwrap());
        let outcome =
            deliver_headless_reply(&pool, keys(), &queue, &reply, async |_| panic!("undone"))
                .await
                .unwrap();
        assert_eq!(outcome, HeadlessOutcome::Undone);
        let drafts = satchel_core::drafts::list(&pool).await.unwrap();
        assert_eq!(drafts.len(), 1);
        assert!(drafts[0].body.starts_with("on it"));

        // The claim lives until the worker has dropped its copy.
        let claims = "SELECT COUNT(*) FROM app_settings WHERE key LIKE 'notification_reply:%'";
        assert_eq!(count(&pool, claims).await, 1);
        acknowledge_headless_reply(&pool, "r-6").await.unwrap();
        assert_eq!(count(&pool, claims).await, 0);
    }

    /// A claim that cannot be written leaves no draft behind, or a rerun
    /// could send what is already saved.
    #[tokio::test]
    async fn a_kept_reply_and_its_claim_are_one_transaction() {
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        sqlx::query(
            "CREATE TRIGGER no_claim BEFORE INSERT ON app_settings
             WHEN NEW.key LIKE 'notification_reply:%'
             BEGIN SELECT RAISE(ABORT, 'crash'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let draft = fallback_draft(&pool, &binding("m"), "typed", "Reply")
            .await
            .unwrap();
        let chat = ChatDraft {
            account_id: "a".into(),
            thread_id: "t".into(),
            peer: "boss@example.test".into(),
            body: "typed".into(),
        };
        for unsent in [Unsent::Mail(draft), Unsent::Chat(chat)] {
            assert!(keep_unsent(&pool, &queue, &unsent, Some("r-7"))
                .await
                .is_err());
        }
        assert!(satchel_core::drafts::list(&pool).await.unwrap().is_empty());
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM chat_reply_drafts").await,
            0
        );
    }

    /// The key locks between the banner and the reply: the text of an
    /// encrypted chat must not become a server draft, whether or not the
    /// announced message still exists.
    #[tokio::test]
    async fn an_unsent_chat_reply_never_reaches_the_server_drafts() {
        let pool = pool().await;
        answered_chat(&pool, "m").await;
        sqlx::query("UPDATE messages SET trust_metadata = '{\"root_encryption\":true}'")
            .execute(&pool)
            .await
            .unwrap();
        let keys_at = |unlocked| KeyHost::Fake {
            encrypts: true,
            unlocked,
        };
        let (reply, target) = banner_reply(&pool, keys_at(true), "m").await;
        assert_eq!(reply, BannerReply::DirectEncryptedChat);
        let posted = ReplyBinding {
            target,
            chat: true,
            encrypted: true,
            ..binding("m")
        };
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let locked = headless("r-8", posted.clone());
        let outcome = deliver_headless_reply(&pool, keys_at(false), &queue, &locked, async |_| {
            panic!("nothing may be sent")
        })
        .await
        .unwrap();
        assert_eq!(outcome, HeadlessOutcome::Draft);

        sqlx::query("DELETE FROM messages")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM threads")
            .execute(&pool)
            .await
            .unwrap();
        let gone = headless("r-9", posted);
        let outcome = deliver_headless_reply(&pool, keys_at(false), &queue, &gone, async |_| {
            panic!("nothing may be sent")
        })
        .await
        .unwrap();
        assert_eq!(outcome, HeadlessOutcome::Draft);

        assert_eq!(count(&pool, "SELECT COUNT(*) FROM sync_queue").await, 0);
        assert!(satchel_core::drafts::list(&pool).await.unwrap().is_empty());
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM chat_reply_drafts
                 WHERE body = 'on it' AND peer = 'boss@example.test'"
            )
            .await,
            2
        );
    }

    /// Identity decides membership; the spelling sent to is the sender's.
    #[tokio::test]
    async fn a_chat_reply_keeps_the_recipients_spelling() {
        let pool = pool().await;
        answered_chat(&pool, "m").await;
        sqlx::query("UPDATE messages SET from_address = 'Boss@Example.Test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let banner = posted(&pool, "m").await;
        assert_eq!(banner.target.as_deref(), Some("Boss@example.test"));
        let plan = plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap();
        assert_eq!(sent(plan).to, ["Boss@example.test"]);
        sqlx::query("UPDATE messages SET from_address = 'boss@example.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        let changed = plan_reply(&pool, keys(), &banner, "ok", "Reply")
            .await
            .unwrap();
        assert!(changed.send.is_none() && changed.chat_draft.is_some());
    }

    #[tokio::test]
    async fn an_unsafe_headless_reply_becomes_one_draft() {
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let banner = posted(&pool, "m").await;
        sqlx::query("UPDATE messages SET list_id = 'dev.x.test' WHERE id = 'm'")
            .execute(&pool)
            .await
            .unwrap();
        // Unsafe by now, and a message that is gone altogether.
        let gone = binding("gone");
        for reply in [headless("r-3", banner), headless("r-4", gone)] {
            for _ in 0..2 {
                let outcome = deliver_headless_reply(&pool, keys(), &queue, &reply, async |_| {
                    panic!("nothing may be sent")
                })
                .await
                .unwrap();
                assert_eq!(outcome, HeadlessOutcome::Draft);
            }
        }
        let drafts = satchel_core::drafts::list(&pool).await.unwrap();
        assert_eq!(drafts.len(), 2);
        assert!(drafts.iter().all(|draft| draft.body == "on it"));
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

    /// The chat banner's reply, planned against a changed mailbox: kept, not sent.
    async fn kept(pool: &SqlitePool, keys: KeyHost<'_>, banner: &ReplyBinding) {
        let plan = plan_reply(pool, keys, banner, "on it", "Reply")
            .await
            .unwrap();
        assert!(plan.send.is_none(), "{:?}", plan.send);
        assert_eq!(plan.chat_draft.expect("kept for the chat").body, "on it");
    }

    #[tokio::test]
    async fn a_chat_reply_never_leaves_as_plain_mail() {
        // Plain mail inside a chat: the answered message stopped being a chat line.
        let mixed = pool().await;
        answered_chat(&mixed, "m").await;
        let banner = posted(&mixed, "m").await;
        assert!(banner.chat);
        sqlx::query("UPDATE messages SET chat_version = NULL WHERE id = 'm'")
            .execute(&mixed)
            .await
            .unwrap();
        kept(&mixed, keys(), &banner).await;
        assert_eq!(
            banner_reply(&mixed, keys(), "m").await.0,
            BannerReply::ChatComposer
        );

        // No chat line left in the thread at all.
        sqlx::query("UPDATE messages SET chat_version = NULL")
            .execute(&mixed)
            .await
            .unwrap();
        kept(&mixed, keys(), &banner).await;

        // A mail banner whose thread became a chat.
        let turned = pool().await;
        Mail::new("m").insert(&turned).await;
        let banner = posted(&turned, "m").await;
        assert!(!banner.chat);
        answered_chat(&turned, "line").await;
        kept(&turned, keys(), &banner).await;
    }

    #[tokio::test]
    async fn a_lost_key_never_downgrades_the_promised_encryption() {
        let pool = pool().await;
        answered_chat(&pool, "m").await;
        // Nothing encrypted yet: only the banner says it would have been.
        let keys_at = |encrypts| KeyHost::Fake {
            encrypts,
            unlocked: encrypts,
        };
        let (reply, target) = banner_reply(&pool, keys_at(true), "m").await;
        assert_eq!(reply, BannerReply::DirectEncryptedChat);
        let banner = ReplyBinding {
            target,
            chat: true,
            encrypted: true,
            ..binding("m")
        };
        let still = plan_reply(&pool, keys_at(true), &banner, "ok", "Reply")
            .await
            .unwrap();
        assert!(sent(still).chat.expect("a chat line").encryption_required);
        kept(&pool, keys_at(false), &banner).await;
    }

    /// Mail stored before the chat columns were filled from its headers.
    #[tokio::test]
    async fn a_repaired_chat_gets_no_mail_text_field() {
        let pool = pool().await;
        sqlx::query("UPDATE accounts SET provider = 'outlook' WHERE id = 'a'")
            .execute(&pool)
            .await
            .unwrap();
        Mail {
            headers: Some("From: boss@example.test\r\nChat-Version: 1.0"),
            from_count: None,
            ..Mail::new("m")
        }
        .insert(&pool)
        .await;
        satchel_core::db::data_repairs::run_repair(
            &pool,
            &satchel_core::db::reply_headers::REPLY_HEADERS,
            10,
            None,
            |_| {},
        )
        .await
        .unwrap();
        // Chats is off.
        assert_eq!(banner(&pool, "m").await.0, BannerReply::ChatComposer);
        assert!(plan(&pool, "m", "ok").await.unwrap().send.is_none());
    }

    fn boss_keypair() -> satchel_core::utils::pgp_engine::GeneratedKeyPair {
        satchel_core::utils::pgp_engine::generate_keypair(
            &satchel_core::utils::pgp_engine::GenerateKeyRequest {
                uid: "Boss <boss@example.test>",
                algorithm: "ed25519",
                expires_in: "never",
                passphrase: None,
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn the_header_lookup_keeps_the_senders_key_like_sync() {
        use crate::providers::outlook::AnnouncementHeaders;
        let pool = pool().await;
        sqlx::query("UPDATE accounts SET provider = 'outlook' WHERE id = 'a'")
            .execute(&pool)
            .await
            .unwrap();
        satchel_core::db::labs::LabsRepository::new(&pool)
            .set(satchel_core::db::labs::CHATS, true)
            .await
            .unwrap();
        let pair = tokio::task::spawn_blocking(boss_keypair).await.unwrap();
        let header = satchel_core::autocrypt::format_header(
            "boss@example.test",
            satchel_core::autocrypt::PreferEncrypt::Mutual,
            &satchel_core::utils::pgp_engine::autocrypt_keydata(
                &pair.private_armored,
                "boss@example.test",
            )
            .unwrap(),
        );
        let peers = satchel_core::db::autocrypt_peers::AutocryptPeerRepository::new(&pool);
        for (id, dmarc, kept) in [("spoofed", Some("fail"), false), ("m", None, true)] {
            Mail {
                headers: None,
                ..Mail::new(id)
            }
            .insert(&pool)
            .await;
            sqlx::query("UPDATE messages SET remote_id = id, date = ? WHERE id = ?")
                .bind("2026-01-01T10:00:00Z")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            let found = AnnouncementHeaders {
                from_mailbox_count: Some(1),
                autocrypt_headers: vec![header.clone()],
                autocrypt_eligible: true,
                auth_dmarc: dmarc.map(str::to_string),
                ..Default::default()
            };
            fill_list_headers_with(
                &pool,
                id,
                &mut false,
                |_, _, _| async move { Ok(Some(found)) },
            )
            .await
            .unwrap();
            let peer = peers.get("a", "boss@example.test").await.unwrap();
            assert_eq!(
                peer.is_some_and(|peer| peer.public_key.is_some()),
                kept,
                "{id}"
            );
        }
    }

    #[tokio::test]
    async fn a_mobile_reply_to_a_chat_never_reaches_the_mail_composer() {
        use crate::commands::notification_navigation::{mobile_reply_target, NotificationAction};
        let pool = pool().await;
        Mail::new("m").insert(&pool).await;
        let mail = mobile_reply_target(&pool, "t", Some("m"), false, "typed")
            .await
            .unwrap();
        assert_eq!(
            (mail.action, mail.message_id.as_deref()),
            (NotificationAction::Reply, Some("m"))
        );
        answered_chat(&pool, "line").await;
        // The thread says it, or the banner did.
        for chat in [false, true] {
            let target = mobile_reply_target(&pool, "t", Some("line"), chat, " typed ")
                .await
                .unwrap();
            assert_eq!(target.action, NotificationAction::Chat);
        }
        // A redelivered response keeps one copy.
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM chat_reply_drafts WHERE body = 'typed'"
            )
            .await,
            1
        );
        sqlx::query("UPDATE messages SET chat_version = NULL")
            .execute(&pool)
            .await
            .unwrap();
        let target = mobile_reply_target(&pool, "t", None, true, "")
            .await
            .unwrap();
        assert_eq!(target.action, NotificationAction::Chat);
    }
}
