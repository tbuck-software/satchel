//! Persistent outbox: encapsulates persisted send actions and their execution.
//!
//! Flow:
//! 1. `commands::messages::send_message` calls `persist_send_action` BEFORE attempting
//!    the network send. The action is stored with status='sending'.
//! 2. Worker (or the command itself) calls `execute_send_action`. On success it deletes
//!    the row; on retryable failure it bumps retry_count and sets next_retry_at.
//! 3. On app start, `SyncQueue::reset_sending` retries orphaned remote mutations,
//!    but leaves ambiguous mail deliveries terminal so they cannot be duplicated.
//!    Ambiguous means `submission_started_at` is set: a send that crashed before
//!    the provider saw a byte goes back to `pending` instead of being lost.

use satchel_core::{
    db::{
        messages::{SentMessageError, SentMessageRepository},
        smime::SmimeRepositoryError,
    },
    sync::errors::{SyncError, SyncResult},
};
use sqlx::SqlitePool;

use crate::{
    commands::{
        error::CommandError,
        messages::{
            finish_sent_message_record, persist_sent_message_record_in_transaction,
            sent_message_request, OutgoingMessageInput, SendMessageResult,
        },
        pgp, smime,
    },
    email::build::{build_rfc822, with_bcc_delivery_header},
    providers::{provider_for_stored_account, traits::OutgoingMessage},
    sync::queue::QueuedAction,
    utils::mailbox::normalized_mailbox,
    AppState,
};

pub use satchel_core::sync::queue::ACTION_SEND_MESSAGE;

pub use satchel_core::drafts::send_queue::{build_send_action, SendActionPayload};

#[derive(Debug, sqlx::FromRow)]
struct AccountRow {
    pub id: String,
    pub display_name: String,
    pub provider: String,
    pub email: String,
    pub config: String,
}

/// Where a send runs. Android's background worker has no app: it sends plain
/// mail and unencrypted chat lines, nothing that needs a key session.
#[derive(Clone, Copy)]
pub enum SendHost<'a> {
    App(&'a tauri::AppHandle),
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    Headless(&'a std::path::Path),
}

pub async fn execute_send_action(
    pool: &SqlitePool,
    app: &tauri::AppHandle,
    state: &AppState,
    action: &QueuedAction,
) -> crate::sync::errors::SyncResult<SendMessageResult> {
    execute_send_action_in(pool, SendHost::App(app), state, action).await
}

pub async fn execute_send_action_in(
    pool: &SqlitePool,
    host: SendHost<'_>,
    state: &AppState,
    action: &QueuedAction,
) -> crate::sync::errors::SyncResult<SendMessageResult> {
    let _work = state.sync_activity.start_work();
    let payload: SendActionPayload = serde_json::from_value(action.payload.clone())
        .map_err(|err| format!("decode send payload: {err}"))?;

    // Idempotency pre-check: if a message with this stable Message-ID already exists
    // locally as `is_sent=1`, the previous attempt actually succeeded — recover the
    // bookkeeping and don't re-send.
    if let Some(mid) = payload.message_id_header.as_deref() {
        if let Some(existing) = sqlx::query_as::<_, (String, String)>(
            "SELECT id, thread_id FROM messages WHERE message_id_header = ? AND is_sent = 1 LIMIT 1",
        )
        .bind(mid)
        .fetch_optional(pool)
        .await
        .map_err(|err| err.to_string())?
        {
            return Ok(SendMessageResult {
                status: "sent".into(),
                thread_id: existing.1,
                message_id: existing.0,
                queued_id: Some(action.id.clone()),
                undo_until: None,
            });
        }
    }

    let account = sqlx::query_as::<_, AccountRow>(
        "SELECT id, display_name, provider, email, config FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(&payload.account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("account lookup failed: {err}"))?;
    let config = crate::utils::oauth::refresh_account_config(
        pool,
        &account.id,
        &account.provider,
        &account.config,
    )
    .await?;

    let provider = provider_for_stored_account(
        pool,
        &account.id,
        &account.provider,
        &config,
        &account.email,
        None,
    )?;

    let mut outgoing = build_outgoing_message(
        pool,
        &payload.input,
        &payload.account_id,
        payload.message_id_header.clone(),
    )
    .await?;
    let request_rr = sqlx::query_scalar::<_, String>(
        "SELECT value FROM app_settings WHERE key = 'compose.send_read_receipts'",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .map(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
    .unwrap_or(false);
    if asks_for_read_receipt(request_rr, &payload.input) {
        let rr_addr = outgoing
            .reply_to
            .clone()
            .or_else(|| outgoing.from_address.clone())
            .unwrap_or_else(|| account.email.clone());
        outgoing.request_read_receipt_to = Some(rr_addr);
    }
    if let Some(chat) = payload.input.chat.as_ref() {
        apply_chat_autocrypt(
            pool,
            host,
            state,
            &mut outgoing,
            &payload.account_id,
            &account.email,
            chat,
        )
        .await?;
    }
    match host {
        SendHost::App(app) => {
            apply_pgp_send_transform(
                pool,
                app,
                state,
                &mut outgoing,
                &account.email,
                &account.display_name,
            )
            .await?;
            apply_smime_send_transform(
                pool,
                app,
                state,
                &mut outgoing,
                &account.email,
                &account.display_name,
            )
            .await?;
        }
        // Left for the app, which can ask for the key.
        SendHost::Headless(_) if needs_key_session(&outgoing) => {
            return Err("backend.errors.pgpSigningKeyUnavailable".to_string().into());
        }
        SendHost::Headless(_) => {}
    }
    apply_bcc_delivery_header(&mut outgoing, recipient_source(&account.provider));
    // Resolve the sender identity before handing the message to a provider.
    // Providers that submit MIME (Outlook, and Gmail via messages.send) build
    // the From header from these fields; leaving them None produced an empty
    // "From:" and relied on the API to fill it in.
    if outgoing
        .from_address
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
    {
        outgoing.from_address = Some(account.email.clone());
    }
    if outgoing
        .from_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none()
        && !account.display_name.trim().is_empty()
    {
        outgoing.from_name = Some(account.display_name.clone());
    }

    // Decide where the Sent copy comes from before send consumes the message —
    // SMTP-only accounts need it APPENDed to the remote Sent folder below.
    let sent_copy = (account.provider == "imap" && !provider.submission_files_sent_copy())
        .then(|| sent_copy_source(&outgoing));

    // A reminder that cannot be stored must be refused here, not discovered
    // after the mail is out.
    if let Some(due) = payload.input.follow_up_at.as_deref() {
        if chrono::DateTime::parse_from_rfc3339(due).is_err() {
            return Err(crate::sync::errors::SyncError::Permanent(
                "backend.errors.followUpTimestampInvalid".into(),
            ));
        }
    }

    // Point of no return. Before this line a crash cannot have produced a
    // delivery, so recovery may send the row again; after it, it may not.
    state
        .queue
        .mark_submission_started(pool, &action.id)
        .await?;
    let wire_reply = wire_reply_context(&outgoing);
    let wire_copy = provider.send_returning_wire_copy(outgoing).await?;

    // The Sent copy's job, the local record, the draft cleanup and the send
    // row's removal commit together: after this call a restart finds either
    // all of it or nothing, and nothing is the only state that still asks the
    // user whether the mail went out.
    let sent_copy = match sent_copy.and_then(|source| source.resolve(wire_copy)) {
        Some(raw) => {
            // Same choice as the local copy, so the server copy can replace it.
            let folder_hint =
                satchel_core::db::sent_copies::preferred_sent_folder(pool, &account.id)
                    .await
                    .ok()
                    .flatten()
                    .map(|folder| folder.remote_path);
            Some((raw, folder_hint))
        }
        None => None,
    };
    commit_accepted_send(AcceptedSend {
        pool,
        queue: &state.queue,
        action_id: &action.id,
        account_id: &account.id,
        account_email: &account.email,
        account_display_name: &account.display_name,
        input: &payload.input,
        message_id_header: payload.message_id_header.as_deref(),
        draft_revision: payload.draft_revision,
        draft_reference: payload.draft_reference.as_ref(),
        wire_reply,
        sent_copy,
    })
    .await
    .map_err(|error| crate::sync::errors::SyncError::Delivered(error.encoded()))
}

/// Everything the database must learn once a provider accepted a mail.
pub(crate) struct AcceptedSend<'a> {
    pub pool: &'a SqlitePool,
    pub queue: &'a satchel_core::sync::queue::SyncQueue,
    pub action_id: &'a str,
    pub account_id: &'a str,
    pub account_email: &'a str,
    pub account_display_name: &'a str,
    pub input: &'a OutgoingMessageInput,
    pub message_id_header: Option<&'a str>,
    /// The draft revision the send owns.
    pub draft_revision: Option<i64>,
    /// Identity of the draft as captured when the send was queued.
    pub draft_reference: Option<&'a satchel_core::db::remote_content::ContentReference>,
    /// Reply headers of the mail as sent; used when its parent thread is gone.
    pub wire_reply: Option<satchel_core::db::messages::ReplyThreadContext>,
    /// The raw copy and the Sent folder to file it in; `None` when the server
    /// files its own.
    pub sent_copy: Option<(Vec<u8>, Option<String>)>,
}

/// Record an accepted send in one transaction: the local sent message, the
/// job that APPENDs the server copy, the draft's cleanup and the removal of
/// the send row.
pub(crate) async fn commit_accepted_send(
    accepted: AcceptedSend<'_>,
) -> Result<SendMessageResult, CommandError> {
    let AcceptedSend {
        pool,
        queue,
        action_id,
        account_id,
        account_email,
        account_display_name,
        input,
        message_id_header,
        draft_revision,
        draft_reference,
        wire_reply,
        sent_copy,
    } = accepted;
    let mut request = sent_message_request(
        account_id,
        account_email,
        account_display_name,
        input,
        message_id_header,
    )?;
    let failed = |stage: &str, error: String| {
        tracing::error!(target: "outbox", "accepted send not recorded ({stage}): {error}");
        CommandError::new("backend.errors.sentMessagePersistenceFailed")
    };
    // No draft lock here: the record and its jobs commit first, and the draft
    // cleanup takes the lock afterwards.
    let mut tx;
    let result;
    let mut thread_gone = false;
    loop {
        let reply_context = if thread_gone {
            wire_reply.clone()
        } else {
            match SentMessageRepository::new(pool)
                .reply_context_for(&request)
                .await
            {
                // What went on the wire wins over a guess from the thread,
                // which picks the newest message once the parent is gone.
                Ok(Some(context)) => Some(wire_reply.clone().unwrap_or(context)),
                Ok(None) => None,
                Err(SentMessageError::ReplyThreadNotFound { .. }) => {
                    thread_gone = true;
                    request.thread_id = None;
                    continue;
                }
                Err(error) => return Err(CommandError::from(error)),
            }
        };
        let mut attempt = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|error| failed("begin", error.to_string()))?;
        match persist_sent_message_record_in_transaction(
            &mut attempt,
            request.clone(),
            reply_context,
            input,
        )
        .await
        {
            Ok(done) => {
                tx = attempt;
                result = done;
                break;
            }
            // The parent thread went away after the mail left: record the mail
            // in a thread of its own rather than lose it.
            Err(error) if !thread_gone && is_reply_thread_missing(&error) => {
                drop(attempt);
                thread_gone = true;
                request.thread_id = None;
            }
            Err(error) => return Err(error),
        }
    }
    if let Some((raw, folder_hint)) = sent_copy.as_ref() {
        satchel_core::sync::remote_mutations::enqueue_append_sent_in_transaction(
            &mut tx,
            queue,
            account_id,
            raw,
            folder_hint.as_deref(),
        )
        .await
        .map_err(|error| failed("append job", error))?;
    }
    let cleanup_job = match input.draft_id.as_deref() {
        Some(draft_id) => Some(
            satchel_core::sync::remote_mutations::enqueue_sent_draft_cleanup_in_transaction(
                &mut tx,
                queue,
                account_id,
                draft_id,
                draft_reference,
                draft_revision,
            )
            .await
            .map_err(|error| failed("draft cleanup job", error))?,
        ),
        None => None,
    };
    sqlx::query("DELETE FROM sync_queue WHERE id = ? AND action_type = ?")
        .bind(action_id)
        .bind(ACTION_SEND_MESSAGE)
        .execute(&mut *tx)
        .await
        .map_err(|error| failed("send row", error.to_string()))?;
    tx.commit()
        .await
        .map_err(|error| failed("commit", error.to_string()))?;
    queue.wake_worker();
    if let (Some(draft_id), Some(job_id)) = (input.draft_id.as_deref(), cleanup_job.as_deref()) {
        // Best effort now; the committed job retries it if this cannot finish.
        if let Err(error) = satchel_core::drafts::cleanup_sent_draft(
            pool,
            queue,
            account_id,
            draft_id,
            draft_reference,
            draft_revision,
            Some(job_id),
        )
        .await
        {
            tracing::warn!("sent message's draft cleanup deferred to its job: {error}");
        }
    }
    finish_sent_message_record(pool, account_email, account_display_name, &request, &result).await;
    Ok(result)
}

fn is_reply_thread_missing(error: &CommandError) -> bool {
    error.key == "backend.errors.replyThreadNotFound"
}

/// In-Reply-To and References as the mail went out, for a reply whose parent
/// thread no longer exists. Read from the outgoing message, not from the Sent
/// copy, which skip-mode and POP3 accounts never build.
fn wire_reply_context(
    outgoing: &satchel_core::providers::traits::OutgoingMessage,
) -> Option<satchel_core::db::messages::ReplyThreadContext> {
    (outgoing.in_reply_to.is_some() || !outgoing.references.is_empty()).then(|| {
        satchel_core::db::messages::ReplyThreadContext {
            in_reply_to: outgoing.in_reply_to.clone(),
            references: outgoing.references.clone(),
        }
    })
}

/// Where the copy filed in the remote Sent folder comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SentCopy {
    /// A crypto transform already produced the wire form. It is the only
    /// version that exists in ciphertext — rebuilding would file the plaintext.
    Prebuilt(String),
    /// Nothing was transformed: the transport's own bytes are the copy.
    Transport,
}

impl SentCopy {
    fn resolve(self, wire_copy: Option<Vec<u8>>) -> Option<Vec<u8>> {
        match self {
            SentCopy::Prebuilt(raw) => Some(raw.into_bytes()),
            SentCopy::Transport => wire_copy,
        }
    }
}

fn sent_copy_source(outgoing: &OutgoingMessage) -> SentCopy {
    match outgoing
        .raw_rfc822_override
        .as_deref()
        .filter(|raw| !raw.trim().is_empty())
    {
        Some(raw) => SentCopy::Prebuilt(raw.to_string()),
        None => SentCopy::Transport,
    }
}

/// Whether a send asks for a read receipt: when the setting is on, and never
/// for mail Satchel sends on its own (a rule's forward), which nobody wrote
/// and whose recipient owes no one a receipt.
fn asks_for_read_receipt(setting_on: bool, input: &OutgoingMessageInput) -> bool {
    setting_on && input.auto_submitted.is_none()
}

async fn build_outgoing_message(
    pool: &SqlitePool,
    input: &OutgoingMessageInput,
    account_id: &str,
    message_id_header: Option<String>,
) -> Result<OutgoingMessage, String> {
    let normalize = |values: &[String]| {
        crate::commands::messages::normalize_recipients(values).map_err(|error| error.encoded())
    };
    let to = normalize(&input.to)?;
    let cc = normalize(&input.cc)?;
    let bcc = normalize(&input.bcc)?;
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err("missing recipient address".to_string());
    }

    let reply_context = if let Some(thread_id) = input.thread_id.as_deref() {
        Some(
            SentMessageRepository::new(pool)
                .load_reply_context(account_id, thread_id, input.reply_to_message_id.as_deref())
                .await
                .map_err(|error| CommandError::from(error).encoded())?,
        )
    } else {
        None
    };

    let attachments = input
        .attachments
        .iter()
        .map(|att| crate::providers::traits::OutgoingAttachment {
            filename: att.filename.clone(),
            mime_type: att.mime_type.clone(),
            content_base64: att.content_base64.clone(),
            content_id: att.content_id.clone(),
            inline: att.inline,
        })
        .collect::<Vec<_>>();

    Ok(OutgoingMessage {
        from_address: input.from_address.clone(),
        from_name: input.from_name.clone(),
        reply_to: input.reply_to.clone(),
        to,
        cc,
        bcc,
        recipient_names: crate::commands::messages::recipient_display_names(&[
            &input.to, &input.cc, &input.bcc,
        ]),
        subject: input.subject.clone(),
        body: input.body.clone(),
        body_html: input.body_html.clone(),
        in_reply_to: reply_context.as_ref().and_then(|c| c.in_reply_to.clone()),
        references: reply_context
            .as_ref()
            .map(|c| c.references.clone())
            .unwrap_or_default(),
        attachments,
        message_id_header,
        request_read_receipt_to: None,
        raw_rfc822_override: None,
        smime_sign_with_cert_id: input.smime_sign_with_cert_id.clone(),
        smime_encrypt_to_recipients: input.smime_encrypt_to_recipients,
        pgp_sign_with_key_id: input.pgp_sign_with_key_id.clone(),
        pgp_encrypt_to_recipients: input.pgp_encrypt_to_recipients,
        priority: input.priority.clone(),
        auto_submitted: input.auto_submitted.clone(),
        extra_headers: input
            .chat
            .as_ref()
            .map(satchel_core::chat::chat_extra_headers)
            .unwrap_or_default(),
        recipient_public_keys: Vec::new(),
    })
}

/// Apply PGP/MIME signing and/or encryption (RFC 3156).
///
/// Runs before the S/MIME transform and bails if both are requested: layering
/// the two produces a message almost nothing can read, and silently dropping
/// one of them would be worse.
async fn apply_pgp_send_transform(
    pool: &SqlitePool,
    app: &tauri::AppHandle,
    state: &AppState,
    outgoing: &mut OutgoingMessage,
    fallback_from_address: &str,
    fallback_from_name: &str,
) -> Result<(), String> {
    let sign_key = outgoing.pgp_sign_with_key_id.clone();
    let encrypt = outgoing.pgp_encrypt_to_recipients;
    if sign_key.is_none() && !encrypt {
        return Ok(());
    }

    if outgoing.smime_sign_with_cert_id.is_some() || outgoing.smime_encrypt_to_recipients {
        return Err("backend.errors.pgpSmimeConflict".to_string());
    }

    let original = build_rfc822(
        outgoing,
        Some(fallback_from_address),
        Some(fallback_from_name),
    )
    .map_err(|error| error.encoded())?;
    // An encrypted Delta Chat message hides what its envelope would tell:
    // the real Subject and group name ride inside the encrypted entity.
    let protected = encrypt.then(|| protected_chat_parts(outgoing)).flatten();
    let entity = match protected.as_ref() {
        Some((lines, _)) => crate::email::pgp_mime::with_protected_headers(
            &crate::email::pgp_mime::signable_entity(&original),
            lines,
        ),
        None => crate::email::pgp_mime::signable_entity(&original),
    };

    let signature = match sign_key.as_deref() {
        Some(key_id) => {
            let (armored_key, passphrase) = pgp::load_private_signing_key(app, state, pool, key_id)
                .await
                .map_err(|_| "backend.errors.pgpSigningKeyUnavailable".to_string())?;
            // A queued message keeps the key it was composed with; the sender
            // may have changed since, or the key expired.
            check_signing_sender(&armored_key, outgoing, fallback_from_address)?;
            Some(
                crate::utils::pgp_engine::sign_detached(
                    &armored_key,
                    &passphrase,
                    entity.as_bytes(),
                )
                .map_err(|_| "backend.errors.pgpSignFailed".to_string())?,
            )
        }
        None => None,
    };

    if encrypt {
        let recipients = crypto_recipients(outgoing);
        // Autocrypt peers arrive with their keys; everyone else's come from
        // the keyring.
        let mut keys = if outgoing.recipient_public_keys.is_empty() {
            pgp::resolve_recipient_public_keys(pool, app, &recipients)
                .await
                .map_err(|_| "backend.errors.pgpRecipientKeyMissing".to_string())?
        } else {
            outgoing.recipient_public_keys.clone()
        };

        // Encrypt to self as well. The Sent copy is the ciphertext that went on
        // the wire; without our own key it is an archive we cannot read.
        let own_address = sender_identity(outgoing, fallback_from_address);
        let own_keys = pgp::resolve_recipient_public_keys(pool, app, &[own_address])
            .await
            .map_err(|_| "backend.errors.pgpOwnKeyMissing".to_string())?;
        for key in own_keys {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }

        // Sign-then-encrypt per RFC 3156 §6.2: the signature travels inside the
        // ciphertext, so it is not exposed to anyone who cannot decrypt.
        let plaintext = match (signature.as_deref(), protected.is_some()) {
            (Some(sig), true) => crate::email::pgp_mime::signed_multipart(&entity, sig),
            (Some(sig), false) => {
                crate::email::pgp_mime::signed_entity_for_encryption(&original, sig)
            }
            (None, _) => entity.clone(),
        };
        let ciphertext = crate::utils::pgp_engine::encrypt_to(&keys, plaintext.as_bytes())
            .map_err(|_| "backend.errors.pgpEncryptFailed".to_string())?;
        let envelope = match protected.as_ref() {
            Some((_, outer)) => {
                build_rfc822(outer, Some(fallback_from_address), Some(fallback_from_name))
                    .map_err(|error| error.encoded())?
            }
            None => original.clone(),
        };
        outgoing.raw_rfc822_override = Some(crate::email::pgp_mime::build_encrypted(
            &envelope,
            &ciphertext,
        ));
        return Ok(());
    }

    if let Some(sig) = signature {
        outgoing.raw_rfc822_override = Some(crate::email::pgp_mime::build_signed(&original, &sig));
    }
    Ok(())
}

/// For an encrypted Delta Chat message: the header lines that go inside the
/// ciphertext, and the message as its envelope shows it, with a neutral
/// Subject (`[...]`, the spec's `hcp_chat` policy) and no group name.
/// `To` stays readable outside: Gmail and Graph take the recipients from the
/// headers (`RecipientSource::Headers`), and Delta Chat versions without
/// header protection read the members from the outer `To`. `None` for any
/// other message. The group id stays outside: groups are matched by it and
/// by the `Gr.` Message-ID (spec.md "Groups").
fn protected_chat_parts(outgoing: &OutgoingMessage) -> Option<(Vec<String>, OutgoingMessage)> {
    let is_chat = outgoing
        .extra_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Chat-Version"));
    if !is_chat {
        return None;
    }
    let mut lines = vec![crate::email::build::header_line(
        "Subject",
        &outgoing.subject,
    )];
    let mut outer = outgoing.clone();
    outer.subject = "[...]".to_string();
    outer.extra_headers.retain(|(name, value)| {
        let hidden = name.eq_ignore_ascii_case("Chat-Group-Name");
        if hidden {
            lines.push(crate::email::build::header_line(name, value));
        }
        !hidden
    });
    Some((lines, outer))
}

fn needs_key_session(outgoing: &OutgoingMessage) -> bool {
    outgoing.pgp_sign_with_key_id.is_some()
        || outgoing.pgp_encrypt_to_recipients
        || outgoing.smime_sign_with_cert_id.is_some()
        || outgoing.smime_encrypt_to_recipients
}

/// Autocrypt Level 1 for a Delta Chat message ("Header injection in outbound
/// mail", "Message encryption"): our `Autocrypt:` header when we hold a key
/// for the From address, and PGP/MIME encryption to the peers' Autocrypt keys
/// and our own when the recommendation for every recipient is "encrypt". The
/// message is signed. A key locked again since the send was queued (a
/// restart) holds it in the Outbox with `pgpSigningKeyUnavailable`, a retryable error,
/// until the key is unlocked, unless the sender chose unsigned
/// (`commands::chats::signing_decision`).
async fn apply_chat_autocrypt(
    pool: &SqlitePool,
    host: SendHost<'_>,
    state: &AppState,
    outgoing: &mut OutgoingMessage,
    account_id: &str,
    fallback_from_address: &str,
    chat: &satchel_core::chat::ChatSendOptions,
) -> Result<(), String> {
    let from = sender_identity(outgoing, fallback_from_address);
    let recipients = crypto_recipients(outgoing);
    let own_key = match host {
        SendHost::App(app) => crate::commands::pgp::own_private_key_for(pool, app, &from).await?,
        SendHost::Headless(profile) => {
            crate::commands::pgp::own_private_key_in(pool, profile, &from).await?
        }
    };
    let plan =
        crate::commands::chats::chat_encryption_plan_for(pool, own_key, account_id, &recipients)
            .await?;
    let unlocked = match plan.own_key.as_ref() {
        Some((key_id, _)) => pgp::key_is_unlocked(state, key_id).await,
        None => false,
    };
    apply_chat_crypto(outgoing, &from, &plan, chat, unlocked)
}

/// The key-independent half of [`apply_chat_autocrypt`]. A chat reply that was
/// promised encryption never falls back to plain text: when the plan cannot
/// encrypt, or our Autocrypt key data cannot be built, the send fails.
fn apply_chat_crypto(
    outgoing: &mut OutgoingMessage,
    from: &str,
    plan: &crate::commands::chats::ChatEncryptionPlan,
    chat: &satchel_core::chat::ChatSendOptions,
    key_unlocked: bool,
) -> Result<(), String> {
    // Sent encrypted: a retry never goes out in plain text.
    crate::commands::chats::encryption_still_possible(chat.encryption_required, plan.encrypts())
        .map_err(str::to_string)?;
    let Some((key_id, armored)) = plan.own_key.as_ref() else {
        return Ok(());
    };
    let keydata = match crate::utils::pgp_engine::autocrypt_keydata(armored, from) {
        Ok(keydata) => keydata,
        // Nothing to announce is fine for a plain chat, not for an encrypted one.
        Err(_) if chat.encryption_required || plan.encrypts() => {
            return Err("backend.errors.chatEncryptionLost".to_string());
        }
        Err(_) => return Ok(()),
    };
    outgoing.extra_headers.push((
        "Autocrypt".to_string(),
        satchel_core::autocrypt::format_header(
            from,
            crate::commands::chats::OWN_PREFER_ENCRYPT,
            &keydata,
        ),
    ));
    // Crypto the sender picked by hand wins; chats never pick S/MIME.
    if outgoing.pgp_encrypt_to_recipients
        || outgoing.smime_encrypt_to_recipients
        || outgoing.smime_sign_with_cert_id.is_some()
        || !plan.encrypts()
    {
        return Ok(());
    }
    let sign = crate::commands::chats::signing_decision(true, key_unlocked, chat.allow_unsigned)
        .map_err(str::to_string)?;
    outgoing.pgp_encrypt_to_recipients = true;
    outgoing.recipient_public_keys = plan.peer_keys.clone();
    if sign {
        outgoing.pgp_sign_with_key_id = Some(key_id.clone());
    }
    Ok(())
}

async fn apply_smime_send_transform(
    pool: &SqlitePool,
    app: &tauri::AppHandle,
    state: &AppState,
    outgoing: &mut OutgoingMessage,
    fallback_from_address: &str,
    fallback_from_name: &str,
) -> SyncResult<()> {
    if outgoing.smime_sign_with_cert_id.is_none() && !outgoing.smime_encrypt_to_recipients {
        return Ok(());
    }

    let original = build_rfc822(
        outgoing,
        Some(fallback_from_address),
        Some(fallback_from_name),
    )?;
    let signing = match outgoing.smime_sign_with_cert_id.as_deref() {
        Some(cert_id) => {
            let material = smime::load_private_signing_material(app, state, pool, cert_id).await?;
            check_smime_signing_sender(&material.1, outgoing, fallback_from_address)
                .map_err(SyncError::Permanent)?;
            Some(material)
        }
        None => None,
    };

    let recipients = if outgoing.smime_encrypt_to_recipients {
        let recipients = crypto_recipients(outgoing);
        let mut certs = smime::resolve_recipient_certs(pool, &recipients)
            .await
            .map_err(smime_recipient_resolution_error)?
            .into_iter()
            .map(|(_, pem)| pem)
            .collect::<Vec<_>>();

        // Encrypt to self as well. The Sent copy is the ciphertext that went on
        // the wire; without our own certificate it is an archive we cannot read.
        let own_address = sender_identity(outgoing, fallback_from_address);
        let own_certs = smime::resolve_recipient_certs(pool, &[own_address])
            .await
            .map_err(own_smime_certificate_error)?;
        for (_, pem) in own_certs {
            if !certs.contains(&pem) {
                certs.push(pem);
            }
        }
        Some(certs)
    } else {
        None
    };
    let crypto_payload = crate::email::smime::protect_message(
        original.as_bytes(),
        signing.as_ref().map(|(key, cert, passphrase)| {
            (
                key.as_str(),
                cert.as_str(),
                passphrase.as_ref().map(|value| value.as_str()),
            )
        }),
        recipients.as_deref(),
    )?;

    let crypto = String::from_utf8_lossy(&crypto_payload).to_string();
    outgoing.raw_rfc822_override = Some(merge_delivery_headers(&original, &crypto));
    Ok(())
}

/// How the send endpoint learns who the recipients are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecipientSource {
    /// Gmail `messages.send` and Graph `/me/sendMail` read them from the
    /// headers and strip Bcc before delivery.
    Headers,
    /// SMTP takes them from the envelope. A Bcc header on this path would
    /// reach every To and Cc recipient.
    Envelope,
}

fn recipient_source(provider: &str) -> RecipientSource {
    match provider {
        "gmail" | "outlook" => RecipientSource::Headers,
        _ => RecipientSource::Envelope,
    }
}

/// The crypto transforms build their base message without a `Bcc:` header, so
/// a header-addressed endpoint would drop those recipients without a word —
/// after having encrypted for them. Add the header to the delivery headers
/// only, which keeps it outside the signed or encrypted entity.
fn apply_bcc_delivery_header(outgoing: &mut OutgoingMessage, source: RecipientSource) {
    if source != RecipientSource::Headers || outgoing.bcc.is_empty() {
        return;
    }
    let Some(raw) = outgoing
        .raw_rfc822_override
        .as_deref()
        .filter(|raw| !raw.trim().is_empty())
    else {
        // No crypto override: the provider builds the headers itself and
        // already uses `build_rfc822_with_bcc`.
        return;
    };
    let with_bcc = with_bcc_delivery_header(raw, &outgoing.bcc);
    outgoing.raw_rfc822_override = Some(with_bcc);
}

/// Every address a crypto transform has to encrypt for, in header order.
fn crypto_recipients(outgoing: &OutgoingMessage) -> Vec<String> {
    let mut recipients = Vec::new();
    recipients.extend(outgoing.to.iter().cloned());
    recipients.extend(outgoing.cc.iter().cloned());
    recipients.extend(outgoing.bcc.iter().cloned());
    recipients
}

/// The address this message is sent from, resolved the way `build_rfc822`
/// resolves the `From` header.
/// The key chosen when a message was queued must still speak for its sender.
fn check_signing_sender(
    armored_key: &str,
    outgoing: &OutgoingMessage,
    fallback_from_address: &str,
) -> Result<(), String> {
    if pgp::armored_key_can_sign_for(
        armored_key,
        &sender_identity(outgoing, fallback_from_address),
    ) {
        Ok(())
    } else {
        Err("backend.errors.pgpSigningKeyNotForSender".to_string())
    }
}

/// [`check_signing_sender`] for the S/MIME certificate chosen at queue time.
fn check_smime_signing_sender(
    pem_certificate: &str,
    outgoing: &OutgoingMessage,
    fallback_from_address: &str,
) -> Result<(), String> {
    let sender = normalized_mailbox(&sender_identity(outgoing, fallback_from_address));
    let named = crate::utils::smime_engine::certificate_mailboxes(pem_certificate);
    if sender.is_some_and(|sender| named.contains(&sender)) {
        Ok(())
    } else {
        Err("backend.errors.smimeSigningCertNotForSender".to_string())
    }
}

fn sender_identity(outgoing: &OutgoingMessage, fallback_from_address: &str) -> String {
    outgoing
        .from_address
        .as_deref()
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .unwrap_or(fallback_from_address)
        .to_string()
}

/// A missing *own* certificate needs its own key: telling the user a recipient
/// is missing when the gap is on their own side sends them to the wrong place.
fn own_smime_certificate_error(error: SmimeRepositoryError) -> SyncError {
    match error {
        SmimeRepositoryError::MissingRecipients { .. } => {
            SyncError::Permanent("backend.errors.smimeOwnCertificateMissing".to_string())
        }
        other => smime_recipient_resolution_error(other),
    }
}

fn smime_recipient_resolution_error(error: SmimeRepositoryError) -> SyncError {
    // A gap or a tie in the certificate store is the user's to resolve;
    // retrying the send would only repeat the same question.
    let is_permanent = matches!(
        &error,
        SmimeRepositoryError::MissingRecipients { .. }
            | SmimeRepositoryError::AmbiguousRecipients { .. }
    );
    let encoded = CommandError::from(error).encoded();
    if is_permanent {
        SyncError::Permanent(encoded)
    } else {
        SyncError::Transient(encoded)
    }
}

fn merge_delivery_headers(original_rfc822: &str, crypto_rfc822: &str) -> String {
    let original_headers = original_rfc822
        .split_once("\r\n\r\n")
        .or_else(|| original_rfc822.split_once("\n\n"))
        .map(|(headers, _)| headers)
        .unwrap_or(original_rfc822);
    let crypto_trimmed = crypto_rfc822.trim_start_matches(['\r', '\n']);
    // Per logical header, not per line: a folded Content-Type would otherwise
    // lose its first line and leave its parameters attached to the header above.
    let delivery_headers = crate::email::build::split_logical_headers(original_headers)
        .into_iter()
        .filter(|header| !crate::email::build::is_content_header(header))
        .collect::<Vec<_>>()
        .join("\r\n");
    format!("{delivery_headers}\r\n{crypto_trimmed}")
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    #[tokio::test]
    async fn missing_smime_recipient_is_structured_and_permanent_through_the_outbox_path() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("memory db");
        satchel_core::db::init(&pool).await.expect("migrations");

        let error = smime::resolve_recipient_certs(&pool, &["missing@example.test".to_owned()])
            .await
            .expect_err("recipient certificate should be missing");
        let sync_error = smime_recipient_resolution_error(error);

        assert!(sync_error.is_permanent());
        let stored = sync_error.to_string();
        let command_error = CommandError::from(sync_error);
        assert_eq!(
            command_error.key,
            "backend.errors.smimeRecipientCertificateMissing"
        );
        assert_eq!(
            command_error.params.get("recipients"),
            Some(&serde_json::json!("missing@example.test"))
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).expect("structured stored error"),
            serde_json::json!({
                "key": "backend.errors.smimeRecipientCertificateMissing",
                "params": { "recipients": "missing@example.test" }
            })
        );
    }

    fn encrypted_message(plaintext: &str) -> OutgoingMessage {
        OutgoingMessage {
            to: vec!["her@example.test".to_owned()],
            subject: "quarterly figures".to_owned(),
            body: plaintext.to_owned(),
            raw_rfc822_override: Some(
                "To: her@example.test\r\nSubject: quarterly figures\r\n\
                 Content-Type: multipart/encrypted; \
                 protocol=\"application/pgp-encrypted\"; boundary=\"b\"\r\n\r\n\
                 --b--\r\n"
                    .to_owned(),
            ),
            ..Default::default()
        }
    }

    fn chat_key(uid: &str) -> (String, String) {
        let generated = crate::utils::pgp_engine::generate_keypair(
            &crate::utils::pgp_engine::GenerateKeyRequest {
                uid,
                algorithm: "default",
                expires_in: "1y",
                passphrase: None,
            },
        )
        .expect("test key");
        (generated.private_armored, generated.public_armored)
    }

    fn encrypting_plan(armored: &str) -> crate::commands::chats::ChatEncryptionPlan {
        let (_, peer) = chat_key("Peer <peer@example.test>");
        crate::commands::chats::ChatEncryptionPlan {
            own_key: Some(("own".to_string(), armored.to_string())),
            recommendations: vec![(
                "peer@example.test".to_string(),
                satchel_core::autocrypt::Recommendation::Encrypt,
            )],
            peer_keys: vec![peer],
        }
    }

    fn chat_options(required: bool) -> satchel_core::chat::ChatSendOptions {
        satchel_core::chat::ChatSendOptions {
            group_id: None,
            group_name: None,
            allow_unsigned: false,
            encryption_required: required,
        }
    }

    fn reply_from(address: &str) -> OutgoingMessage {
        OutgoingMessage {
            to: vec!["peer@example.test".to_owned()],
            from_address: Some(address.to_owned()),
            subject: "hi".to_owned(),
            body: "secret".to_owned(),
            ..Default::default()
        }
    }

    // `execute_send_action` returns these errors with `?` ahead of
    // `mark_submission_started` and the provider call, so an `Err` here is a
    // send that never reaches the provider.
    #[test]
    fn an_encrypted_chat_reply_fails_instead_of_going_out_in_plain_text() {
        // The key has no user ID for the sender: no Autocrypt key data can be built.
        let (private, _) = chat_key("Bob <bob@example.test>");
        let plan = encrypting_plan(&private);
        let mut outgoing = reply_from("alice@example.test");

        let result = apply_chat_crypto(
            &mut outgoing,
            "alice@example.test",
            &plan,
            &chat_options(true),
            true,
        );

        assert_eq!(result, Err("backend.errors.chatEncryptionLost".to_string()));
        assert!(!outgoing.pgp_encrypt_to_recipients);
        assert!(outgoing.extra_headers.is_empty());
    }

    #[test]
    fn a_plan_that_cannot_encrypt_fails_an_encrypted_chat() {
        let (private, _) = chat_key("Alice <alice@example.test>");
        let mut plan = encrypting_plan(&private);
        plan.recommendations[0].1 = satchel_core::autocrypt::Recommendation::Disable;
        let mut outgoing = reply_from("alice@example.test");

        let result = apply_chat_crypto(
            &mut outgoing,
            "alice@example.test",
            &plan,
            &chat_options(true),
            true,
        );

        assert_eq!(result, Err("backend.errors.chatEncryptionLost".to_string()));
        assert!(!outgoing.pgp_encrypt_to_recipients);
    }

    #[test]
    fn a_user_id_with_a_trailing_comment_still_encrypts_the_chat() {
        let (private, _) = chat_key("alice@example.test (work)");
        let plan = encrypting_plan(&private);
        let mut outgoing = reply_from("alice@example.test");

        apply_chat_crypto(
            &mut outgoing,
            "alice@example.test",
            &plan,
            &chat_options(true),
            true,
        )
        .expect("the comment does not change the mailbox");

        assert!(outgoing.pgp_encrypt_to_recipients);
        assert_eq!(outgoing.pgp_sign_with_key_id.as_deref(), Some("own"));
        assert!(outgoing
            .extra_headers
            .iter()
            .any(|(name, _)| name == "Autocrypt"));
    }

    #[test]
    fn a_queued_message_whose_sender_changed_cannot_be_signed_with_the_old_key() {
        let (private, _) = chat_key("Alice <alice@example.test>");
        let message = reply_from("bob@example.test");

        let result = check_signing_sender(&private, &message, "fallback@example.test");

        assert_eq!(
            result,
            Err("backend.errors.pgpSigningKeyNotForSender".to_string())
        );
        assert!(
            check_signing_sender(&private, &reply_from("alice@example.test"), "x@y.test").is_ok()
        );
        // Without a From the account address is the sender.
        let bare = OutgoingMessage::default();
        assert!(check_signing_sender(&private, &bare, "alice@example.test").is_ok());
    }

    #[test]
    fn a_queued_message_whose_sender_changed_cannot_be_signed_with_the_old_certificate() {
        let certificate = crate::utils::smime_engine::generate_keypair(
            &crate::utils::smime_engine::GenerateSmimeRequest {
                name: "Alice",
                email: "alice@example.test",
                passphrase: None,
            },
        )
        .unwrap()
        .pem_certificate;

        assert_eq!(
            check_smime_signing_sender(
                &certificate,
                &reply_from("bob@example.test"),
                "alice@example.test"
            ),
            Err("backend.errors.smimeSigningCertNotForSender".to_string())
        );
        assert!(check_smime_signing_sender(
            &certificate,
            &reply_from("Alice@Example.test"),
            "x@y.test"
        )
        .is_ok());
        // Without a From the account address is the sender.
        let bare = OutgoingMessage::default();
        assert!(check_smime_signing_sender(&certificate, &bare, "alice@example.test").is_ok());
    }

    #[test]
    fn an_automatic_forward_never_asks_for_a_read_receipt() {
        let mut input = OutgoingMessageInput::default();
        assert!(super::asks_for_read_receipt(true, &input));
        assert!(!super::asks_for_read_receipt(false, &input));
        input.auto_submitted = Some("auto-generated".into());
        assert!(!super::asks_for_read_receipt(true, &input));
    }

    #[test]
    fn an_encrypted_send_files_the_ciphertext_instead_of_a_rebuilt_plaintext() {
        const PLAINTEXT: &str = "salary numbers for Q3";
        let outgoing = encrypted_message(PLAINTEXT);

        let copy = sent_copy_source(&outgoing)
            .resolve(Some(b"unused transport bytes".to_vec()))
            .expect("a Sent copy");
        let copy = String::from_utf8(copy).expect("utf-8 copy");

        assert!(copy.contains("multipart/encrypted"));
        assert!(
            !copy.contains(PLAINTEXT),
            "the plaintext body must never reach the remote Sent folder"
        );
        // Rebuilding is what leaked it: build_rfc822 does not know the override.
        assert!(build_rfc822(&outgoing, Some("me@example.test"), None)
            .unwrap()
            .contains(PLAINTEXT));
    }

    #[test]
    fn the_sent_copy_is_the_transport_wire_form_unless_crypto_prebuilt_one() {
        let mut outgoing = OutgoingMessage {
            to: vec!["her@example.test".to_owned()],
            body: "plain text".to_owned(),
            ..Default::default()
        };
        assert_eq!(sent_copy_source(&outgoing), SentCopy::Transport);
        assert_eq!(
            sent_copy_source(&outgoing).resolve(Some(b"WIRE".to_vec())),
            Some(b"WIRE".to_vec())
        );

        // A blank override is not a wire form.
        outgoing.raw_rfc822_override = Some("   \r\n".to_owned());
        assert_eq!(sent_copy_source(&outgoing), SentCopy::Transport);

        outgoing.raw_rfc822_override = Some("RAW".to_owned());
        assert_eq!(
            sent_copy_source(&outgoing).resolve(Some(b"WIRE".to_vec())),
            Some(b"RAW".to_vec())
        );
    }

    #[test]
    fn the_sender_is_not_among_the_recipients_and_needs_its_own_encrypt_to_self_step() {
        let outgoing = OutgoingMessage {
            to: vec!["her@example.test".to_owned()],
            cc: vec!["team@example.test".to_owned()],
            bcc: vec!["chef@example.test".to_owned()],
            ..Default::default()
        };

        let recipients = crypto_recipients(&outgoing);
        assert_eq!(
            recipients,
            vec!["her@example.test", "team@example.test", "chef@example.test"]
        );
        let sender = sender_identity(&outgoing, "me@example.test");
        assert_eq!(sender, "me@example.test");
        assert!(!recipients.contains(&sender));

        let aliased = OutgoingMessage {
            from_address: Some("  alias@example.test  ".to_owned()),
            ..outgoing
        };
        assert_eq!(
            sender_identity(&aliased, "me@example.test"),
            "alias@example.test"
        );
    }

    #[test]
    fn a_crypto_override_carries_bcc_only_where_the_api_reads_recipients_from_headers() {
        for (provider, expect_header) in [
            ("gmail", true),
            ("outlook", true),
            ("imap", false),
            ("pop3", false),
        ] {
            let mut outgoing = OutgoingMessage {
                to: vec!["her@example.test".to_owned()],
                bcc: vec!["chef@example.test".to_owned()],
                raw_rfc822_override: Some(
                    "From: me@example.test\r\nTo: her@example.test\r\n\r\nsigned".to_owned(),
                ),
                ..Default::default()
            };

            apply_bcc_delivery_header(&mut outgoing, recipient_source(provider));

            let raw = outgoing.raw_rfc822_override.as_deref().expect("override");
            assert_eq!(
                raw.contains("Bcc: chef@example.test"),
                expect_header,
                "{provider}: header-addressed APIs need the Bcc header, raw SMTP must never see it"
            );
            // SMTP still reaches the address: the envelope is built from here.
            assert_eq!(outgoing.bcc, vec!["chef@example.test".to_owned()]);
        }
    }

    #[test]
    fn a_send_without_crypto_leaves_the_bcc_header_to_the_provider() {
        let mut outgoing = OutgoingMessage {
            to: vec!["her@example.test".to_owned()],
            bcc: vec!["chef@example.test".to_owned()],
            ..Default::default()
        };

        apply_bcc_delivery_header(&mut outgoing, RecipientSource::Headers);

        assert_eq!(outgoing.raw_rfc822_override, None);
    }

    /// A `Content-Type` long enough to fold, with the `References` header in
    /// front of it so a stray continuation line has somewhere wrong to land.
    fn folded_content_type_message() -> String {
        concat!(
            "From: me@example.test\r\n",
            "References: <a@example.test>\r\n <b@example.test>\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed;\r\n",
            " boundary=\"=_satchel_mixed_0123456789abcdef0123456789abcdef\";\r\n",
            " charset=UTF-8\r\n",
            "\r\n",
            "--=_satchel_mixed_0123456789abcdef0123456789abcdef--\r\n",
        )
        .to_owned()
    }

    #[test]
    fn a_folded_content_type_is_dropped_whole_from_the_delivery_headers() {
        let merged = merge_delivery_headers(
            &folded_content_type_message(),
            "Content-Type: application/pkcs7-mime\r\n\r\nciphertext\r\n",
        );
        let (headers, _) = merged.split_once("\r\n\r\n").expect("header/body split");

        assert!(
            !headers.contains("boundary=\"=_satchel_mixed_"),
            "a continuation of the dropped Content-Type survived: {headers:?}"
        );
        assert!(!headers.contains("charset=UTF-8"));
        assert_eq!(
            headers,
            "From: me@example.test\r\nReferences: <a@example.test>\r\n <b@example.test>\r\n\
             Content-Type: application/pkcs7-mime"
        );
    }

    #[test]
    fn a_folded_header_that_is_kept_survives_byte_for_byte() {
        let original = folded_content_type_message();
        let merged = merge_delivery_headers(&original, "Content-Type: text/plain\r\n\r\nbody\r\n");

        assert!(
            merged.contains("References: <a@example.test>\r\n <b@example.test>\r\n"),
            "the folded References header has to reappear unchanged: {merged:?}"
        );
    }

    #[test]
    fn a_missing_own_certificate_is_reported_separately_from_a_missing_recipient() {
        let error = own_smime_certificate_error(SmimeRepositoryError::MissingRecipients {
            recipients: vec!["me@example.test".to_owned()],
        });

        assert!(error.is_permanent());
        assert_eq!(
            CommandError::from(error).key,
            "backend.errors.smimeOwnCertificateMissing"
        );
    }

    #[test]
    fn smime_repository_failure_stays_redacted_and_retryable() {
        let detail = "near SELECT: private certificate detail";
        let sync_error = smime_recipient_resolution_error(SmimeRepositoryError::Persistence(
            sqlx::Error::Protocol(detail.into()),
        ));

        assert!(!sync_error.is_permanent());
        assert!(matches!(&sync_error, SyncError::Transient(_)));
        let stored = sync_error.to_string();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).expect("structured stored error"),
            serde_json::json!({ "key": "backend.errors.smimeCertificatePersistenceFailed" })
        );
        assert!(!stored.contains(detail));
    }

    #[test]
    fn an_encrypted_chat_hides_subject_and_group_name_in_the_ciphertext() {
        let chat = OutgoingMessage {
            from_address: Some("tom@example.test".into()),
            to: vec!["lena@example.test".into()],
            subject: "Chat: Family: Meet at the station".into(),
            body: "Meet at the station".into(),
            extra_headers: vec![
                ("Chat-Version".into(), "1.0".into()),
                ("Chat-Group-ID".into(), "abcDEF123_-x".into()),
                ("Chat-Group-Name".into(), "Family".into()),
            ],
            ..Default::default()
        };
        let (lines, outer) = protected_chat_parts(&chat).expect("a chat message");
        assert_eq!(
            lines,
            vec![
                "Subject: Chat: Family: Meet at the station".to_string(),
                "Chat-Group-Name: Family".to_string()
            ]
        );
        let envelope = build_rfc822(&outer, None, None).unwrap();
        let encrypted =
            crate::email::pgp_mime::build_encrypted(&envelope, "-----BEGIN PGP MESSAGE-----");
        let (headers, _) = encrypted.split_once("\r\n\r\n").unwrap();
        assert!(headers.contains("\r\nSubject: [...]\r\n"));
        assert!(!encrypted.contains("Meet at the station"));
        assert!(!encrypted.contains("Family"));
        assert!(headers.contains("Chat-Group-ID: abcDEF123_-x"));
        assert!(headers.contains("Chat-Version: 1.0"));

        let entity = crate::email::pgp_mime::with_protected_headers(
            &crate::email::pgp_mime::signable_entity(&build_rfc822(&chat, None, None).unwrap()),
            &lines,
        );
        assert!(entity.starts_with("Subject: Chat: Family: Meet at the station\r\nChat-Group-Name: Family\r\nContent-Type:"));

        // Mail that is not a chat keeps its envelope.
        let mail = OutgoingMessage {
            extra_headers: Vec::new(),
            ..chat
        };
        assert!(protected_chat_parts(&mail).is_none());
    }

    async fn accepted_send_fixture() -> (SqlitePool, satchel_core::sync::queue::SyncQueue, String) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("memory db");
        satchel_core::db::init(&pool).await.expect("migrations");
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.test', 'imap', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .expect("account");
        let queue = satchel_core::sync::queue::SyncQueue::new();
        let input = OutgoingMessageInput {
            to: vec!["you@example.test".into()],
            subject: "Hello".into(),
            body: "Body".into(),
            ..Default::default()
        };
        let action = build_send_action("account".into(), input, None).expect("send action");
        let id = action.id.clone();
        queue.enqueue(&pool, action).await.expect("enqueue");
        queue
            .mark_submission_started(&pool, &id)
            .await
            .expect("submission started");
        (pool, queue, id)
    }

    async fn commit_fixture_send(
        pool: &SqlitePool,
        queue: &satchel_core::sync::queue::SyncQueue,
        id: &str,
    ) -> Result<SendMessageResult, CommandError> {
        commit_fixture_send_with(pool, queue, id, Accepted::default()).await
    }

    #[derive(Default)]
    struct Accepted<'a> {
        draft_id: Option<&'a str>,
        reference: Option<&'a satchel_core::db::remote_content::ContentReference>,
        revision: Option<i64>,
        follow_up_at: Option<&'a str>,
        thread_id: Option<&'a str>,
        raw: Option<&'a [u8]>,
        /// Skip-mode and POP3 accounts have no Sent copy to read headers from.
        no_copy: bool,
        wire_reply: Option<satchel_core::db::messages::ReplyThreadContext>,
    }

    async fn commit_fixture_send_with(
        pool: &SqlitePool,
        queue: &satchel_core::sync::queue::SyncQueue,
        id: &str,
        accepted: Accepted<'_>,
    ) -> Result<SendMessageResult, CommandError> {
        let input = OutgoingMessageInput {
            to: vec!["you@example.test".into()],
            subject: "Hello".into(),
            body: "Body".into(),
            draft_id: accepted.draft_id.map(str::to_string),
            follow_up_at: accepted.follow_up_at.map(str::to_string),
            thread_id: accepted.thread_id.map(str::to_string),
            ..Default::default()
        };
        commit_accepted_send(AcceptedSend {
            pool,
            queue,
            action_id: id,
            account_id: "account",
            account_email: "me@example.test",
            account_display_name: "Me",
            input: &input,
            message_id_header: Some("<fixture@satchel.local>"),
            draft_revision: accepted.revision,
            draft_reference: accepted.reference,
            wire_reply: accepted.wire_reply,
            sent_copy: (!accepted.no_copy).then(|| {
                (
                    accepted
                        .raw
                        .unwrap_or(b"Subject: Hello\r\n\r\nBody")
                        .to_vec(),
                    None,
                )
            }),
        })
        .await
    }

    async fn count(pool: &SqlitePool, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(pool)
            .await
            .expect("count")
    }

    #[tokio::test]
    async fn an_accepted_send_commits_record_job_and_row_removal_together() {
        let (pool, queue, id) = accepted_send_fixture().await;
        commit_fixture_send(&pool, &queue, &id)
            .await
            .expect("commit");

        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE is_sent = 1").await,
            1
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'send_message'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue
                 WHERE action_type = 'remote_mutation' AND status = 'pending'
                   AND json_extract(payload, '$.kind') = 'append_sent'"
            )
            .await,
            1
        );
        // A restart after the commit has nothing left to ask the user about.
        queue.reset_sending(&pool).await.expect("recovery");
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE status = 'delivery_unknown'"
            )
            .await,
            0
        );
    }

    #[tokio::test]
    async fn a_failing_append_job_rolls_the_whole_record_back() {
        let (pool, queue, id) = accepted_send_fixture().await;
        sqlx::query(
            "CREATE TRIGGER refuse_append BEFORE INSERT ON sync_queue
             WHEN json_extract(NEW.payload, '$.kind') = 'append_sent'
             BEGIN SELECT RAISE(ABORT, 'queue full'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");

        commit_fixture_send(&pool, &queue, &id)
            .await
            .expect_err("the failed job must fail the commit, not be logged away");

        // Nothing half-recorded: no sent message without its Sent-copy job, and
        // the send row still tells the user the outcome is unknown.
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE is_sent = 1").await,
            0
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'send_message'
                 AND submission_started_at IS NOT NULL"
            )
            .await,
            1
        );
    }

    async fn insert_draft(pool: &SqlitePool, id: &str) {
        sqlx::query(
            "INSERT OR IGNORE INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('fld-drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts', '2026-01-01', '2026-01-01')",
        )
        .execute(pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, is_draft, created_at, updated_at)
             VALUES (?, 'account', 'fld-drafts', 'draft-thread', 'me@example.test', '[]', '2026-01-01', 1, '2026-01-01', '2026-01-01')",
        )
        .bind(id)
        .execute(pool)
        .await
        .expect("draft");
    }

    async fn draft_revision_of(pool: &SqlitePool, id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT draft_revision + provider_draft_revision FROM messages WHERE id = ?",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("revision")
    }

    async fn draft_reference_of(
        pool: &SqlitePool,
        id: &str,
    ) -> satchel_core::db::remote_content::ContentReference {
        satchel_core::db::remote_content::ContentReference::load(pool, id)
            .await
            .expect("reference")
    }

    #[tokio::test]
    async fn the_sent_draft_goes_with_its_record() {
        let (pool, queue, id) = accepted_send_fixture().await;
        insert_draft(&pool, "draft-1").await;
        let reference = draft_reference_of(&pool, "draft-1").await;
        let revision = draft_revision_of(&pool, "draft-1").await;
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                draft_id: Some("draft-1"),
                reference: Some(&reference),
                revision: Some(revision),
                ..Default::default()
            },
        )
        .await
        .expect("commit");
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE id = 'draft-1'").await,
            0
        );
    }

    #[tokio::test]
    async fn a_draft_that_replaced_the_sent_one_is_kept() {
        let (pool, queue, id) = accepted_send_fixture().await;
        insert_draft(&pool, "draft-1").await;
        let mut reference = draft_reference_of(&pool, "draft-1").await;
        let revision = draft_revision_of(&pool, "draft-1").await;
        // The queue captured another incarnation of this local id.
        reference.created_at = "2025-01-01".into();
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                draft_id: Some("draft-1"),
                reference: Some(&reference),
                revision: Some(revision),
                ..Default::default()
            },
        )
        .await
        .expect("commit");
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE id = 'draft-1'").await,
            1,
            "the replacement draft survives"
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE is_sent = 1").await,
            1
        );
    }

    #[tokio::test]
    async fn a_cleanup_that_fails_leaves_a_durable_job_and_still_records_the_send() {
        let (pool, queue, id) = accepted_send_fixture().await;
        insert_draft(&pool, "draft-1").await;
        let reference = draft_reference_of(&pool, "draft-1").await;
        let revision = draft_revision_of(&pool, "draft-1").await;
        sqlx::query(
            "CREATE TRIGGER refuse_draft_delete BEFORE DELETE ON messages
             WHEN OLD.is_draft = 1 BEGIN SELECT RAISE(ABORT, 'locked'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                draft_id: Some("draft-1"),
                reference: Some(&reference),
                revision: Some(revision),
                ..Default::default()
            },
        )
        .await
        .expect("commit");
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue
                 WHERE json_extract(payload, '$.kind') = 'cleanup_sent_draft'"
            )
            .await,
            1
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE is_sent = 1").await,
            1
        );
        // The job finishes once the draft can go.
        sqlx::query("DROP TRIGGER refuse_draft_delete")
            .execute(&pool)
            .await
            .unwrap();
        // A cleanup that already finished in the commit leaves no job behind.
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM sync_queue WHERE json_extract(payload, '$.kind') = 'cleanup_sent_draft'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(payload) = payload {
            satchel_core::sync::remote_mutations::execute_remote_mutation(
                &pool,
                "account",
                serde_json::from_str(&payload).unwrap(),
            )
            .await
            .expect("cleanup job");
        }
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE id = 'draft-1'").await,
            0
        );
    }

    #[tokio::test]
    async fn an_unstorable_reminder_never_undoes_an_accepted_send() {
        let (pool, queue, id) = accepted_send_fixture().await;
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                follow_up_at: Some("not a timestamp"),
                ..Default::default()
            },
        )
        .await
        .expect("the send is recorded");
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE is_sent = 1").await,
            1
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE json_extract(payload, '$.kind') = 'append_sent'"
            )
            .await,
            1
        );
    }

    #[tokio::test]
    async fn an_edit_made_after_the_send_survives_the_deferred_cleanup() {
        let (pool, queue, id) = accepted_send_fixture().await;
        insert_draft(&pool, "draft-1").await;
        let reference = draft_reference_of(&pool, "draft-1").await;
        let revision = draft_revision_of(&pool, "draft-1").await;
        sqlx::query(
            "CREATE TRIGGER refuse_draft_delete BEFORE DELETE ON messages
             WHEN OLD.is_draft = 1 BEGIN SELECT RAISE(ABORT, 'locked'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                draft_id: Some("draft-1"),
                reference: Some(&reference),
                revision: Some(revision),
                ..Default::default()
            },
        )
        .await
        .expect("commit");
        // The user edits the draft before the job runs.
        sqlx::query("UPDATE messages SET draft_revision = draft_revision + 1 WHERE id = 'draft-1'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER refuse_draft_delete")
            .execute(&pool)
            .await
            .unwrap();
        // A cleanup that already finished in the commit leaves no job behind.
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM sync_queue WHERE json_extract(payload, '$.kind') = 'cleanup_sent_draft'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(payload) = payload {
            satchel_core::sync::remote_mutations::execute_remote_mutation(
                &pool,
                "account",
                serde_json::from_str(&payload).unwrap(),
            )
            .await
            .expect("cleanup job");
        }
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM messages WHERE id = 'draft-1'").await,
            1,
            "the edited draft is newer than what was sent"
        );
    }

    /// Commit a send for `draft-1` that cannot clean it up inline, then change
    /// the draft with `change` and run the durable cleanup job.
    async fn cleanup_after(accepted_revision: Option<i64>, change: &str) -> i64 {
        let (pool, queue, id) = accepted_send_fixture().await;
        insert_draft(&pool, "draft-1").await;
        sqlx::query(
            "UPDATE messages SET subject = 'Hello', body_text = 'Body' WHERE id = 'draft-1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let reference = draft_reference_of(&pool, "draft-1").await;
        sqlx::query(
            "CREATE TRIGGER refuse_draft_delete BEFORE DELETE ON messages
             WHEN OLD.is_draft = 1 BEGIN SELECT RAISE(ABORT, 'locked'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                draft_id: Some("draft-1"),
                reference: Some(&reference),
                revision: accepted_revision,
                ..Default::default()
            },
        )
        .await
        .expect("commit");
        sqlx::query(change).execute(&pool).await.unwrap();
        sqlx::query("DROP TRIGGER refuse_draft_delete")
            .execute(&pool)
            .await
            .unwrap();
        // A cleanup that already finished in the commit leaves no job behind.
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM sync_queue WHERE json_extract(payload, '$.kind') = 'cleanup_sent_draft'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(payload) = payload {
            satchel_core::sync::remote_mutations::execute_remote_mutation(
                &pool,
                "account",
                serde_json::from_str(&payload).unwrap(),
            )
            .await
            .expect("cleanup job");
        }
        count(&pool, "SELECT COUNT(*) FROM messages WHERE id = 'draft-1'").await
    }

    #[tokio::test]
    async fn an_edit_synced_from_the_provider_after_delivery_survives_the_cleanup() {
        // The captured value is the combined revision the editor uses.
        let kept = cleanup_after(
            Some(0),
            "UPDATE messages SET provider_draft_revision = provider_draft_revision + 1 WHERE id = 'draft-1'",
        )
        .await;
        assert_eq!(kept, 1);
        let gone = cleanup_after(
            Some(0),
            "UPDATE messages SET is_read = 1 WHERE id = 'draft-1'",
        )
        .await;
        assert_eq!(gone, 0, "an unchanged draft is still cleaned up");
    }

    #[tokio::test]
    async fn a_send_without_a_captured_revision_always_keeps_its_draft() {
        // A recipient-only edit leaves subject and body as they were.
        let kept = cleanup_after(
            None,
            "UPDATE messages SET to_addresses = '[\"other@example.test\"]' WHERE id = 'draft-1'",
        )
        .await;
        assert_eq!(kept, 1);
        let unchanged =
            cleanup_after(None, "UPDATE messages SET is_read = 1 WHERE id = 'draft-1'").await;
        assert_eq!(unchanged, 1);
    }

    #[tokio::test]
    async fn a_reply_whose_parent_thread_is_gone_is_recorded_in_a_thread_of_its_own() {
        let (pool, queue, id) = accepted_send_fixture().await;
        // No Sent copy exists (skip mode); the headers still come through.
        let result = commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                thread_id: Some("deleted-thread"),
                no_copy: true,
                wire_reply: Some(satchel_core::db::messages::ReplyThreadContext {
                    in_reply_to: Some("<parent@example.test>".into()),
                    references: vec!["<root@example.test>".into(), "<parent@example.test>".into()],
                }),
                ..Default::default()
            },
        )
        .await
        .expect("the delivered mail is still recorded");
        assert_ne!(result.thread_id, "deleted-thread");
        let (in_reply_to, references): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT in_reply_to, references_header FROM messages WHERE is_sent = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(in_reply_to.as_deref(), Some("<parent@example.test>"));
        assert_eq!(
            references.as_deref(),
            Some("<root@example.test> <parent@example.test>")
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE json_extract(payload, '$.kind') = 'append_sent'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'send_message'"
            )
            .await,
            0
        );
    }

    #[tokio::test]
    async fn a_reply_keeps_its_wire_headers_when_the_parent_vanished_but_the_thread_stays() {
        let (pool, queue, id) = accepted_send_fixture().await;
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES ('thread-1', 'account', 'Hello', '2026-01-01', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("thread");
        sqlx::query(
            "INSERT OR IGNORE INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('fld-inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("folder");
        // The answered message is gone; a newer one is all that is left.
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, message_id_header, created_at, updated_at)
             VALUES ('newer', 'account', 'fld-inbox', 'thread-1', 'x@example.test', '[]', '2026-01-02', '<newer@example.test>', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("message");
        commit_fixture_send_with(
            &pool,
            &queue,
            &id,
            Accepted {
                thread_id: Some("thread-1"),
                wire_reply: Some(satchel_core::db::messages::ReplyThreadContext {
                    in_reply_to: Some("<parent@example.test>".into()),
                    references: vec!["<parent@example.test>".into()],
                }),
                ..Default::default()
            },
        )
        .await
        .expect("recorded");
        let in_reply_to: Option<String> =
            sqlx::query_scalar("SELECT in_reply_to FROM messages WHERE is_sent = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(in_reply_to.as_deref(), Some("<parent@example.test>"));
    }
}
