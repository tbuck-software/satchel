//! Delta Chat–compatible chats (Labs → Chats).
//!
//! A chat is a mail thread whose messages carry `Chat-Version`. Reading it
//! uses the ordinary message commands; this module adds what the chat view
//! needs on top (group, members, whether the next message is encrypted) and
//! the quick reply, which goes through the normal outbox.
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::AppHandle;

use crate::commands::error::{CommandError, CommandResult};
use crate::commands::messages::{OutgoingMessageInput, SendMessageResult};
use crate::AppState;
use satchel_core::autocrypt::{self, PreferEncrypt, Recommendation};
use satchel_core::chat::ChatSendOptions;
use satchel_core::db::autocrypt_peers::AutocryptPeerRepository;
use satchel_core::db::chats::{ChatError, ChatRepository, ChatThread};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/chats/"))]
pub struct ChatMemberDto {
    pub address: String,
    pub name: Option<String>,
    /// Autocrypt recommendation for this member: `disable`, `discourage`,
    /// `available` or `encrypt`.
    pub encryption: String,
}

/// A quick reply from a notification that did not go out.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/chats/"))]
pub struct ChatReplyDraftDto {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/chats/"))]
pub struct ChatMetaDto {
    /// Unsent replies for the composer to take up.
    pub reply_drafts: Vec<ChatReplyDraftDto>,
    pub thread_id: String,
    pub account_id: String,
    pub own_address: String,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    /// The other people in the chat, in header order.
    pub members: Vec<ChatMemberDto>,
    /// Whether this account has an OpenPGP key for `own_address`, which
    /// Autocrypt needs to announce and encrypt.
    pub own_key: bool,
    /// The own key's id, for unlocking it before an encrypted reply.
    pub own_key_id: Option<String>,
    /// Whether the own key is unlocked this session, so it can sign.
    pub own_key_unlocked: bool,
    /// Whether the next message will be end-to-end encrypted.
    pub encrypts: bool,
    /// What `recipients_changed` compares with: the user's last reply, or the
    /// chat's first message before there is one.
    pub baseline_recipients: Vec<String>,
    /// Messages in the thread from neither the user nor a member; the chat
    /// view marks them as not part of the chat.
    pub untrusted_message_ids: Vec<String>,
    /// The members differ from the last reply; the reply field asks first.
    pub recipients_changed: bool,
    /// The user has no trusted reply in this chat yet: the first reply
    /// always asks, showing its recipients (ADR 0020).
    pub first_reply: bool,
    /// The chat was encrypted and the next message would not be; the reply
    /// field asks first.
    pub encryption_downgrade: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/chats/"))]
pub struct SendChatMessageInput {
    pub thread_id: String,
    pub text: String,
    /// Send encrypted without a signature although the own key is locked.
    /// Only after the sender declined to unlock it and said so.
    #[serde(default)]
    pub allow_unsigned: bool,
    /// The recipients the sender saw. A reply goes out only to exactly these;
    /// there is no default, so no caller can skip the check.
    pub expected_recipients: Vec<String>,
    /// The sender confirmed recipients that differ from the last reply.
    #[serde(default)]
    pub confirm_recipients: bool,
    /// The sender confirmed sending in plain text in a chat that was encrypted.
    #[serde(default)]
    pub allow_plaintext: bool,
}

impl From<ChatError> for CommandError {
    fn from(error: ChatError) -> Self {
        match error {
            ChatError::NotFound => Self::new("backend.errors.threadNotFound"),
            // The Chats list offers only chats; another thread here is not found as one.
            ChatError::NotAChat => Self::new("backend.errors.threadNotFound"),
            ChatError::Persistence(error) => {
                tracing::error!(error = ?error, "chat persistence failed");
                Self::new("backend.errors.threadPersistenceFailed")
            }
        }
    }
}

/// What Autocrypt allows for one outgoing chat message.
pub(crate) struct ChatEncryptionPlan {
    /// Our private key for the From address: id and armored key.
    pub own_key: Option<(String, String)>,
    pub recommendations: Vec<(String, Recommendation)>,
    /// The peers' keys, one per recipient, when every recipient has one.
    pub peer_keys: Vec<String>,
}

impl ChatEncryptionPlan {
    /// "encrypt" for every recipient, and a key of our own to encrypt to too.
    pub fn encrypts(&self) -> bool {
        self.own_key.is_some()
            && autocrypt::aggregate(
                &self
                    .recommendations
                    .iter()
                    .map(|(_, r)| *r)
                    .collect::<Vec<_>>(),
            ) == Recommendation::Encrypt
    }
}

/// Whether an encrypted chat reply may go out, and whether it is signed.
///
/// Owner decision (PR #125): Autocrypt messages are "signed by the user's
/// Autocrypt key" ("Message encryption"), so a locked key holds an encrypted
/// reply back until it is unlocked. Only a sender who declined to unlock and
/// then chose it sends encrypted but unsigned. Returns whether to sign.
pub(crate) fn signing_decision(
    encrypts: bool,
    key_unlocked: bool,
    allow_unsigned: bool,
) -> Result<bool, &'static str> {
    if !encrypts {
        return Ok(false);
    }
    if key_unlocked {
        return Ok(true);
    }
    if allow_unsigned {
        return Ok(false);
    }
    Err("backend.errors.pgpSigningKeyUnavailable")
}

const CONFIRMATION_NEEDED: &str = "backend.errors.chatConfirmationNeeded";

fn same_set(a: &[String], b: &[String]) -> bool {
    let normalize = |list: &[String]| {
        let mut list = list
            .iter()
            .map(|addr| addr.trim().to_ascii_lowercase())
            .collect::<Vec<_>>();
        list.sort();
        list.dedup();
        list
    };
    normalize(a) == normalize(b)
}

/// Whether a chat reply may go out without asking (again). Any mail can thread
/// into a chat, so a reply never goes to recipients the sender has not seen,
/// to recipients that differ from the last reply unless confirmed, or in
/// plain text where the chat was encrypted unless confirmed.
pub(crate) fn confirmation_decision(
    chat: &ChatThread,
    encrypts: bool,
    input: &SendChatMessageInput,
) -> Result<(), &'static str> {
    if !same_set(&input.expected_recipients, &chat.recipients) {
        return Err(CONFIRMATION_NEEDED);
    }
    if (chat.recipients_changed || chat.first_reply) && !input.confirm_recipients {
        return Err(CONFIRMATION_NEEDED);
    }
    if chat.encrypted_before && !encrypts && !input.allow_plaintext {
        return Err(CONFIRMATION_NEEDED);
    }
    Ok(())
}

/// A queued chat reply that was encrypted when it was sent stays encrypted:
/// when its retry can no longer encrypt it, it waits in the Outbox.
pub(crate) fn encryption_still_possible(
    required: bool,
    encrypts: bool,
) -> Result<(), &'static str> {
    if required && !encrypts {
        return Err("backend.errors.chatEncryptionLost");
    }
    Ok(())
}

/// Satchel announces `prefer-encrypt=mutual`, as Delta Chat does by default
/// (spec.md "Encryption": "`prefer-encrypt=mutual` MAY be set by default").
pub(crate) const OWN_PREFER_ENCRYPT: PreferEncrypt = PreferEncrypt::Mutual;

pub(crate) async fn chat_encryption_plan(
    pool: &SqlitePool,
    app: &AppHandle,
    account_id: &str,
    from_address: &str,
    recipients: &[String],
) -> Result<ChatEncryptionPlan, String> {
    let own_key = crate::commands::pgp::own_private_key_for(pool, app, from_address).await?;
    chat_encryption_plan_for(pool, own_key, account_id, recipients).await
}

/// [`chat_encryption_plan`] with our key already looked up.
pub(crate) async fn chat_encryption_plan_for(
    pool: &SqlitePool,
    own_key: Option<(String, String)>,
    account_id: &str,
    recipients: &[String],
) -> Result<ChatEncryptionPlan, String> {
    let peers = AutocryptPeerRepository::new(pool);
    let mut recommendations = Vec::with_capacity(recipients.len());
    let mut peer_keys = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let peer = peers
            .get(account_id, recipient)
            .await
            .map_err(|error| error.to_string())?;
        recommendations.push((
            recipient.clone(),
            autocrypt::recommend(peer.as_ref(), OWN_PREFER_ENCRYPT, false),
        ));
        if let Some(key) = peer.and_then(|peer| peer.public_key) {
            peer_keys.push(key);
        }
    }
    Ok(ChatEncryptionPlan {
        own_key,
        recommendations,
        peer_keys,
    })
}

fn meta_dto(chat: ChatThread, plan: &ChatEncryptionPlan, key_unlocked: bool) -> ChatMetaDto {
    let members = chat
        .recipients
        .iter()
        .map(|address| ChatMemberDto {
            address: address.clone(),
            name: chat.names.get(address).cloned(),
            encryption: plan
                .recommendations
                .iter()
                .find(|(addr, _)| addr == address)
                .map(|(_, r)| r.as_str())
                .unwrap_or(Recommendation::Disable.as_str())
                .to_string(),
        })
        .collect();
    ChatMetaDto {
        thread_id: chat.thread_id,
        account_id: chat.account_id,
        own_address: chat.own_address,
        group_id: chat.group_id,
        group_name: chat.group_name,
        members,
        own_key: plan.own_key.is_some(),
        own_key_id: plan.own_key.as_ref().map(|(id, _)| id.clone()),
        own_key_unlocked: plan.own_key.is_some() && key_unlocked,
        encrypts: plan.encrypts(),
        baseline_recipients: chat.baseline_recipients,
        untrusted_message_ids: chat.untrusted_message_ids,
        recipients_changed: chat.recipients_changed,
        first_reply: chat.first_reply,
        encryption_downgrade: chat.encrypted_before && !plan.encrypts(),
        reply_drafts: Vec::new(),
    }
}

async fn own_key_unlocked(state: &AppState, plan: &ChatEncryptionPlan) -> bool {
    match plan.own_key.as_ref() {
        Some((key_id, _)) => crate::commands::pgp::key_is_unlocked(state, key_id).await,
        None => false,
    }
}

#[tauri::command]
pub async fn get_chat_meta(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    thread_id: String,
) -> CommandResult<ChatMetaDto> {
    let chat = ChatRepository::new(pool.inner()).thread(&thread_id).await?;
    let plan = chat_encryption_plan(
        pool.inner(),
        &app,
        &chat.account_id,
        &chat.own_address,
        &chat.recipients,
    )
    .await
    .map_err(CommandError::unexpected)?;
    let unlocked = own_key_unlocked(state.inner(), &plan).await;
    let kept = satchel_core::db::chats::reply_drafts(pool.inner(), &chat)
        .await
        .map_err(CommandError::unexpected)?;
    Ok(ChatMetaDto {
        reply_drafts: kept
            .into_iter()
            .map(|draft| ChatReplyDraftDto {
                id: draft.id,
                text: draft.text,
            })
            .collect(),
        ..meta_dto(chat, &plan, unlocked)
    })
}

/// The outgoing message for a quick reply in `chat`.
pub(crate) fn chat_reply_input(
    chat: &ChatThread,
    text: &str,
    allow_unsigned: bool,
    encryption_required: bool,
) -> OutgoingMessageInput {
    let sender = if chat.account_name.trim().is_empty() {
        chat.own_address.as_str()
    } else {
        chat.account_name.as_str()
    };
    OutgoingMessageInput {
        to: chat.recipients.clone(),
        subject: satchel_core::chat::chat_subject(sender, chat.group_name.as_deref(), text),
        body: text.to_string(),
        thread_id: Some(chat.thread_id.clone()),
        reply_to_message_id: chat.reply_to_message_id.clone(),
        from_address: Some(chat.own_address.clone()),
        chat: Some(ChatSendOptions {
            group_id: chat.group_id.clone(),
            group_name: chat.group_name.clone(),
            allow_unsigned,
            encryption_required,
        }),
        ..Default::default()
    }
}

/// The composer sent or cleared these kept replies.
#[tauri::command]
pub async fn discard_chat_reply_drafts(
    pool: tauri::State<'_, SqlitePool>,
    ids: Vec<String>,
) -> CommandResult<()> {
    satchel_core::db::chats::discard_reply_drafts(pool.inner(), &ids)
        .await
        .map_err(CommandError::unexpected)
}

/// Send a chat line now: no Undo window, no signature, plain text. The
/// outbox adds the chat headers and Autocrypt (`sync::outbox`).
#[tauri::command]
pub async fn send_chat_message(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: SendChatMessageInput,
) -> CommandResult<SendMessageResult> {
    let text = input.text.trim_end().to_string();
    if text.trim().is_empty() {
        // The reply field sends nothing empty; reaching this is a bug.
        return Err(CommandError::new("backend.errors.unexpected"));
    }
    let chat = ChatRepository::new(pool.inner())
        .thread(&input.thread_id)
        .await?;
    if chat.recipients.is_empty() {
        // A chat always has someone on the other side; none is a bug.
        return Err(CommandError::new("backend.errors.unexpected"));
    }
    // Ask before queueing, not after: a reply held back in the outbox for a
    // passphrase is one the sender thinks has gone.
    let plan = chat_encryption_plan(
        pool.inner(),
        &app,
        &chat.account_id,
        &chat.own_address,
        &chat.recipients,
    )
    .await
    .map_err(CommandError::unexpected)?;
    confirmation_decision(&chat, plan.encrypts(), &input).map_err(CommandError::new)?;
    let unlocked = own_key_unlocked(state.inner(), &plan).await;
    signing_decision(plan.encrypts(), unlocked, input.allow_unsigned).map_err(CommandError::new)?;
    let outgoing = chat_reply_input(&chat, &text, input.allow_unsigned, plan.encrypts());
    crate::commands::messages::send_message_inner(
        app,
        state.inner(),
        pool.inner(),
        chat.account_id.clone(),
        outgoing,
        crate::commands::messages::SendMode::Immediate,
        None,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn chat(group: Option<(&str, &str)>) -> ChatThread {
        ChatThread {
            thread_id: "th".into(),
            account_id: "acc".into(),
            account_name: "Tom".into(),
            own_address: "tom@example.test".into(),
            group_id: group.map(|g| g.0.to_string()),
            group_name: group.map(|g| g.1.to_string()),
            recipients: vec!["lena@example.test".into(), "jonas@example.test".into()],
            names: BTreeMap::from([("lena@example.test".to_string(), "Lena".to_string())]),
            reply_to_message_id: Some("m-last".into()),
            baseline_recipients: vec!["lena@example.test".into(), "jonas@example.test".into()],
            recipients_changed: false,
            encrypted_before: false,
            untrusted_message_ids: Vec::new(),
            first_reply: false,
        }
    }

    #[test]
    fn a_reply_answers_the_latest_message_with_chat_headers() {
        let input = chat_reply_input(
            &chat(Some(("abcDEF123_-x", "Family"))),
            "Hello group",
            false,
            false,
        );
        assert_eq!(input.to, vec!["lena@example.test", "jonas@example.test"]);
        assert_eq!(input.subject, "Chat: Family: Hello group");
        assert_eq!(input.reply_to_message_id.as_deref(), Some("m-last"));
        assert_eq!(input.thread_id.as_deref(), Some("th"));
        assert_eq!(input.from_address.as_deref(), Some("tom@example.test"));
        assert_eq!(
            input.chat.as_ref().and_then(|c| c.group_id.as_deref()),
            Some("abcDEF123_-x")
        );
        assert!(input.body_html.is_none());
        assert!(input.signature_id.is_none());

        let one = chat_reply_input(&chat(None), "hi", true, true);
        assert!(one.chat.as_ref().is_some_and(|c| c.encryption_required));
        assert!(one.chat.as_ref().is_some_and(|c| c.allow_unsigned));
        assert_eq!(one.subject, "Message from Tom");
        assert!(one.chat.as_ref().is_some_and(|c| c.group_id.is_none()));
    }

    #[test]
    fn meta_reports_each_member_and_encrypts_only_with_every_key() {
        let plan = ChatEncryptionPlan {
            own_key: Some(("k".into(), "armored".into())),
            recommendations: vec![
                ("lena@example.test".into(), Recommendation::Encrypt),
                ("jonas@example.test".into(), Recommendation::Disable),
            ],
            peer_keys: vec!["lena-key".into()],
        };
        let dto = meta_dto(chat(None), &plan, false);
        assert_eq!(dto.own_key_id.as_deref(), Some("k"));
        assert!(!dto.own_key_unlocked);
        assert_eq!(dto.members[0].name.as_deref(), Some("Lena"));
        assert_eq!(dto.members[0].encryption, "encrypt");
        assert_eq!(dto.members[1].encryption, "disable");
        assert!(dto.own_key);
        assert!(!dto.encrypts);

        let all = ChatEncryptionPlan {
            recommendations: vec![
                ("lena@example.test".into(), Recommendation::Encrypt),
                ("jonas@example.test".into(), Recommendation::Encrypt),
            ],
            ..plan
        };
        assert!(all.encrypts());
        let no_own_key = ChatEncryptionPlan {
            own_key: None,
            ..all
        };
        assert!(!no_own_key.encrypts());
    }

    #[test]
    fn a_locked_key_holds_an_encrypted_reply_unless_unsigned_was_chosen() {
        // Unencrypted: nothing to sign, nothing to ask.
        assert_eq!(signing_decision(false, false, false), Ok(false));
        // Encrypted with the key unlocked: signed.
        assert_eq!(signing_decision(true, true, false), Ok(true));
        // Encrypted, locked: held back with a key the frontend answers with an unlock.
        assert_eq!(
            signing_decision(true, false, false),
            Err("backend.errors.pgpSigningKeyUnavailable")
        );
        // The sender declined to unlock and chose unsigned.
        assert_eq!(signing_decision(true, false, true), Ok(false));
    }

    fn send_input(expected: &[&str], confirm: bool, plaintext: bool) -> SendChatMessageInput {
        SendChatMessageInput {
            thread_id: "th".into(),
            text: "hi".into(),
            allow_unsigned: false,
            expected_recipients: expected.iter().map(|a| a.to_string()).collect(),
            confirm_recipients: confirm,
            allow_plaintext: plaintext,
        }
    }

    #[test]
    fn a_reply_goes_only_to_the_recipients_the_sender_saw() {
        let members: &[&str] = &["jonas@example.test", "LENA@example.test"];
        let plain = chat(None);
        assert_eq!(
            confirmation_decision(&plain, false, &send_input(members, false, false)),
            Ok(())
        );
        // Members changed since the meta was read: ask again.
        assert_eq!(
            confirmation_decision(
                &plain,
                false,
                &send_input(&["lena@example.test"], false, false)
            ),
            Err(CONFIRMATION_NEEDED)
        );

        let changed = ChatThread {
            recipients_changed: true,
            baseline_recipients: vec!["lena@example.test".into()],
            ..chat(None)
        };
        assert_eq!(
            confirmation_decision(&changed, false, &send_input(members, false, false)),
            Err(CONFIRMATION_NEEDED)
        );
        // Confirmed, but for another set than the one there is now.
        assert_eq!(
            confirmation_decision(
                &changed,
                false,
                &send_input(&["lena@example.test"], true, false)
            ),
            Err(CONFIRMATION_NEEDED)
        );
        assert_eq!(
            confirmation_decision(&changed, false, &send_input(members, true, false)),
            Ok(())
        );
    }

    #[test]
    fn the_first_reply_in_a_group_waits_for_a_yes() {
        let group = ChatThread {
            first_reply: true,
            ..chat(Some(("abcDEF123_-x", "Family")))
        };
        assert_eq!(
            confirmation_decision(&group, false, &send_input(BOTH, false, false)),
            Err(CONFIRMATION_NEEDED)
        );
        assert_eq!(
            confirmation_decision(&group, false, &send_input(BOTH, true, false)),
            Ok(())
        );
    }

    const BOTH: &[&str] = &["lena@example.test", "jonas@example.test"];

    #[test]
    fn a_retry_that_can_no_longer_encrypt_waits() {
        assert_eq!(encryption_still_possible(true, true), Ok(()));
        assert_eq!(encryption_still_possible(false, false), Ok(()));
        assert_eq!(
            encryption_still_possible(true, false),
            Err("backend.errors.chatEncryptionLost")
        );
    }

    #[test]
    fn an_encrypted_chat_falls_back_to_plain_text_only_when_confirmed() {
        let encrypted = ChatThread {
            encrypted_before: true,
            ..chat(None)
        };
        assert_eq!(
            confirmation_decision(&encrypted, true, &send_input(BOTH, false, false)),
            Ok(())
        );
        assert_eq!(
            confirmation_decision(&encrypted, false, &send_input(BOTH, false, false)),
            Err(CONFIRMATION_NEEDED)
        );
        assert_eq!(
            confirmation_decision(&encrypted, false, &send_input(BOTH, false, true)),
            Ok(())
        );
    }
}
