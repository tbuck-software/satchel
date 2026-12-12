use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::sync::errors::{SyncError, SyncResult};
pub use crate::workflow::remote_marker::WorkflowMarker;

pub use postroom::SourceCheckpoint as SyncCheckpoint;

/// A rule as the provider holds it, in the provider's own JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRule {
    pub id: String,
    pub body: serde_json::Value,
    /// The provider's version tag of the rule, when it gives one: a delete
    /// that sends it fails if the rule changed meanwhile.
    pub etag: Option<String>,
}

/// Why a create was not confirmed.
#[derive(Debug)]
pub struct RuleCreateError {
    pub error: SyncError,
    /// The request may have reached the provider, so the rule may exist.
    pub maybe_created: bool,
}

impl RuleCreateError {
    /// Nothing left the machine, or the provider refused it.
    pub fn not_created(error: SyncError) -> Self {
        Self {
            error,
            maybe_created: false,
        }
    }

    pub fn maybe_created(error: SyncError) -> Self {
        Self {
            error,
            maybe_created: true,
        }
    }

    /// An error status: a client error is a refusal, a timeout or a server
    /// error says nothing about what happened.
    pub fn answered(status: u16, error: SyncError) -> Self {
        Self {
            error,
            maybe_created: status == 408 || !(400..500).contains(&status),
        }
    }

    /// The request failed on the way.
    pub fn transport(error: &reqwest::Error, message: String) -> Self {
        Self {
            error: message.into(),
            maybe_created: !(error.is_connect() || error.is_builder()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteFolder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMessageRemoval {
    pub remote_id: String,
    pub source_folder: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMessageState {
    pub remote_id: String,
    /// None means the snapshot only establishes presence and must not clobber
    /// locally known flag state.
    pub is_read: Option<bool>,
    pub is_starred: Option<bool>,
    /// Satchel's Done/Snooze marker on this copy (IMAP keywords). `None`:
    /// the snapshot does not say, and the stored marker stays.
    #[serde(default)]
    pub workflow_marker: Option<WorkflowMarker>,
}

/// A folder's UIDVALIDITY and UIDNEXT, as read by SELECT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderUidCursor {
    pub uidvalidity: u32,
    /// `None` when the server omitted UIDNEXT; the generation still counts.
    pub uid_next: Option<u32>,
}

/// The last folder state whose flags were fully reconciled, for providers
/// that can report only what changed since (IMAP CONDSTORE).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagBaseline {
    pub uidvalidity: u32,
    pub modseq: u64,
}

/// Where one moved message landed, as the server reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedUid {
    pub source_folder: String,
    pub source_uid: String,
    pub target_uid: String,
    /// UIDVALIDITY of the target folder for `target_uid`.
    pub target_uidvalidity: u32,
}

/// The `COPYUID` answers of one move. Empty when the server sent none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveReceipt {
    pub copies: Vec<CopiedUid>,
}

/// A folder snapshot and what it says about the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagSnapshot {
    pub snapshot: RemoteMessageStateSnapshot,
    /// The folder's HIGHESTMODSEQ before the read: the baseline for the next
    /// incremental one. `None` without CONDSTORE.
    pub highest_modseq: Option<u64>,
    /// Flags were read only for messages changed since the baseline; the
    /// other states carry presence alone.
    pub incremental: bool,
    /// QRESYNC: the UIDs expunged since the baseline. When set, `snapshot`
    /// lists only messages whose flags changed, not every message present.
    pub vanished: Option<Vec<std::ops::RangeInclusive<u32>>>,
}

/// A presence/flag snapshot plus the identity generation in which its remote
/// ids are meaningful. IMAP supplies UIDVALIDITY; providers with globally
/// stable ids leave it empty.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteMessageStateSnapshot {
    pub states: Vec<RemoteMessageState>,
    pub remote_uidvalidity: Option<u32>,

    /// Whether the folder lets Satchel create its own keywords
    /// (`PERMANENTFLAGS` with `\*`). `None` for providers without keywords.
    #[serde(default)]
    pub custom_keywords: Option<KeywordSupport>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteIdTranslation {
    pub source_id: String,
    pub target_id: String,
}

/// The id inside the angle brackets of a `List-Id` value, lowercased:
/// `Dev list <dev.lists.example.org>` is `dev.lists.example.org`.
pub fn normalize_list_id(value: &str) -> Option<String> {
    let value = value.trim();
    let inner = match (value.rfind('<'), value.rfind('>')) {
        (Some(open), Some(close)) if open < close => &value[open + 1..close],
        _ => value,
    };
    let inner = inner.trim().to_lowercase();
    (!inner.is_empty() && inner.len() <= 255).then_some(inner)
}

/// The number of mailboxes in a From header value (groups count their members).
/// `None` when it cannot be counted with confidence: nothing in it, or a part
/// that is not an address.
pub fn from_mailbox_count(raw: &str) -> Option<i64> {
    let (mut count, mut seen_text) = (0i64, false);
    let (mut quoted, mut angle, mut comment) = (false, false, 0u32);
    let mut escaped = false;
    let mut segment_has_at = false;
    let finish = |has_at: &mut bool, text: &mut bool, count: &mut i64| -> bool {
        let ok = !*text || *has_at;
        if *text && *has_at {
            *count += 1;
        }
        *has_at = false;
        *text = false;
        ok
    };
    for c in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if comment > 0 {
            match c {
                '\\' => escaped = true,
                '(' => comment += 1,
                ')' => comment -= 1,
                _ => {}
            }
            continue;
        }
        if quoted {
            match c {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            seen_text = true;
            continue;
        }
        match c {
            '"' => {
                quoted = true;
                seen_text = true;
            }
            '(' => comment = 1,
            '<' => {
                angle = true;
                seen_text = true;
            }
            '>' => angle = false,
            '@' => {
                segment_has_at = true;
                seen_text = true;
            }
            // A group name ends at its colon; it is not a mailbox.
            ':' if !angle => {
                seen_text = false;
                segment_has_at = false;
            }
            ',' | ';' if !angle => {
                if !finish(&mut segment_has_at, &mut seen_text, &mut count) {
                    return None;
                }
            }
            c if !c.is_whitespace() => seen_text = true,
            _ => {}
        }
    }
    if !finish(&mut segment_has_at, &mut seen_text, &mut count) || quoted || angle {
        return None;
    }
    (count > 0).then_some(count)
}

/// The normalized `List-Id` of a raw header block.
pub fn list_id_from_headers(headers: &str) -> Option<String> {
    super::imap::parse_header_value(headers, "List-Id")
        .as_deref()
        .and_then(normalize_list_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageEnvelope {
    pub remote_id: String,
    /// IMAP UIDs are only stable inside one UIDVALIDITY generation. Other
    /// providers leave this empty.
    #[serde(default)]
    pub remote_uidvalidity: Option<u32>,
    pub remote_thread_id: Option<String>,
    /// Complete wire source for download-only providers whose server copy may
    /// be removed after ingestion. Other providers fetch originals on demand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_source: Option<Vec<u8>>,
    /// Provider mailbox/label ids currently attached to this message.
    /// Gmail uses these to prevent account-wide history events from being
    /// persisted into whichever folder cursor happened to observe them.
    #[serde(default)]
    pub mailbox_ids: Vec<String>,
    #[serde(default)]
    pub message_id_header: Option<String>,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    pub subject: String,
    pub snippet: String,
    pub from_address: String,
    pub from_name: Option<String>,
    pub to_addresses: Vec<String>,
    pub cc_addresses: Vec<String>,
    #[serde(default)]
    pub bcc_addresses: Vec<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub remote_draft_id: Option<String>,
    /// The version of a server draft, where the ids alone do not tell one
    /// edit from another (Outlook's etag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_draft_version: Option<String>,
    pub date_rfc3339: String,
    /// Provider receive time, independent of the sender's Date header.
    #[serde(default)]
    pub received_at_rfc3339: Option<String>,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    #[serde(default)]
    pub is_read: bool,
    #[serde(default)]
    pub is_starred: bool,
    /// Satchel's Done/Snooze marker as the server holds it for this copy
    /// (IMAP keywords, Gmail labels). `None`: the provider does not say, and
    /// the stored marker stays.
    #[serde(default)]
    pub workflow_marker: Option<WorkflowMarker>,
    /// Raw VCALENDAR text extracted from a `text/calendar` MIME part. Used by the
    /// ingest pipeline to populate `calendar_invites` even when the calendar is
    /// not embedded in the visible body. Defaults to None for providers that don't
    /// surface attachment content (Gmail/Outlook HTTP APIs).
    #[serde(default)]
    pub body_calendar: Option<String>,
    /// Raw S/MIME enveloped-data payload extracted from application/pkcs7-mime.
    #[serde(default)]
    pub smime_encrypted: Option<Vec<u8>>,
    /// Raw S/MIME signed MIME bundle extracted from multipart/signed or pkcs7 MIME.
    #[serde(default)]
    pub smime_signed: Option<Vec<u8>>,
    /// Raw OpenPGP signed MIME bundle extracted from RFC 3156 multipart/signed.
    #[serde(default)]
    pub pgp_signed: Option<Vec<u8>>,
    #[serde(default)]
    pub trust: MessageTrust,
    /// Raw `List-Unsubscribe` header value (RFC 2369) — used by the auto-unsubscribe
    /// banner to offer one-click unsubscribe.
    #[serde(default)]
    pub list_unsubscribe: Option<String>,
    /// Raw `List-Unsubscribe-Post` header value (RFC 8058) — presence signals
    /// one-click HTTP POST is available without user confirmation.
    #[serde(default)]
    pub list_unsubscribe_post: Option<String>,
    /// The mailing list's `List-Id` (RFC 2919), reduced by `normalize_list_id`.
    #[serde(default)]
    pub list_id: Option<String>,
    /// How many mailboxes the From header named (`from_mailbox_count`); `None`
    /// when it could not be counted. Providers store only the first address.
    #[serde(default)]
    pub from_mailbox_count: Option<i64>,
    /// The provider showed the full header block, so a missing `list_id` is
    /// proof there is no List-Id. Providers that report `provider_size` leave it.
    #[serde(default)]
    pub headers_complete: bool,
    /// The size the provider reports for the whole message, when it does so
    /// without an extra request. Search sizes fall back on it.
    #[serde(default)]
    pub provider_size: Option<i64>,
    /// SPF verdict from the receiving provider's Authentication-Results header (RFC 8601).
    #[serde(default)]
    pub auth_spf: Option<String>,
    /// DKIM verdict from the receiving provider's Authentication-Results header (RFC 8601).
    #[serde(default)]
    pub auth_dkim: Option<String>,
    /// DMARC verdict from the receiving provider's Authentication-Results header (RFC 8601).
    #[serde(default)]
    pub auth_dmarc: Option<String>,
    /// The spam-relevant headers the message row does not keep
    /// (`X-Spam-Status`, `List-Id`, …), as `spam::tokenizer` extracts them.
    /// Only providers that see the raw header block fill it.
    #[serde(default)]
    pub spam_hint_headers: Option<String>,
    /// Satchel's own IMAP keywords on the message, lower case
    /// (`$satchelfwd`, `$satchelfiled`): what the account's Sieve
    /// script did to it. See [`crate::rules`]. Only IMAP fills it.
    #[serde(default)]
    pub satchel_marks: Vec<String>,
    /// Delta Chat headers (`Chat-Version`, `Chat-Group-*`), when the message
    /// has them. Only providers that see the header block fill it.
    #[serde(default)]
    pub chat: Option<crate::chat::ChatHeaders>,
    /// Every raw `Autocrypt:` header value, in order. The ingest picks the one
    /// valid header for the sender (`autocrypt::select_header`).
    #[serde(default)]
    pub autocrypt_headers: Vec<String>,
    /// The message may update Autocrypt peer state at all: not a
    /// `multipart/report`, not more than one `From` address ("Updating
    /// Autocrypt Peer State"). False when the provider cannot tell.
    #[serde(default)]
    pub autocrypt_eligible: bool,
    #[serde(default)]
    pub attachments: Vec<RemoteAttachment>,
}

/// Parse only the receiver's topmost Authentication-Results header.
/// Unknown providers fail closed because their header-stripping boundary is unknown.
pub fn trusted_authentication_results(
    value: &str,
    receiver: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let cleaned = authentication_tokens(value);
    let Some((authserv, _)) = cleaned.split_once(';') else {
        return (None, None, None);
    };
    let authserv = authserv.trim().to_ascii_lowercase();
    let receiver = receiver.to_ascii_lowercase();
    let trusted = match receiver.as_str() {
        "gmail" | "imap.gmail.com" | "pop.gmail.com" => authserv == "mx.google.com",
        // Outlook's usual header has no authserv-id; a sender-supplied ID is
        // insufficient until its stripping boundary is established.
        _ => false,
    };
    if !trusted {
        return (None, None, None);
    }
    parse_authentication_results(&cleaned)
}

/// Remove comments, including nested/escaped comments, and quoted property values.
fn authentication_tokens(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for character in value.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if (depth > 0 || quoted) && character == '\\' {
            escaped = true;
            continue;
        }
        if depth > 0 {
            match character {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
        } else if character == '"' {
            quoted = !quoted;
            output.push(' ');
        } else if !quoted {
            if character == '(' {
                depth = 1;
                output.push(' ');
            } else {
                output.push(character);
            }
        }
    }
    output
}

pub fn parse_authentication_results(
    value: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut spf = None;
    let mut dkim = None;
    let mut dmarc = None;
    let cleaned = authentication_tokens(value);
    for result in cleaned.split(';').skip(1) {
        let Some((method, result)) = result.trim().split_once('=') else {
            continue;
        };
        let verdict = result
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let method = method.trim().to_ascii_lowercase();
        let recognised = match method.as_str() {
            "spf" => matches!(
                verdict.as_str(),
                "pass" | "fail" | "softfail" | "neutral" | "none" | "temperror" | "permerror"
            ),
            "dkim" => matches!(
                verdict.as_str(),
                "pass" | "fail" | "none" | "neutral" | "policy" | "temperror" | "permerror"
            ),
            "dmarc" => matches!(
                verdict.as_str(),
                "pass" | "fail" | "none" | "temperror" | "permerror"
            ),
            _ => false,
        };
        if !recognised {
            continue;
        }
        match method.as_str() {
            "spf" if spf.is_none() => spf = Some(verdict),
            "dkim" if dkim.is_none() => dkim = Some(verdict),
            "dmarc" if dmarc.is_none() => dmarc = Some(verdict),
            _ => {}
        }
    }
    (spf, dkim, dmarc)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageTrust {
    /// Set only while parsing a complete MIME tree with a covered display body.
    #[serde(default)]
    pub root_crypto: bool,
    #[serde(default)]
    pub root_encryption: bool,
    #[serde(default)]
    pub root_inline_signature: bool,
    /// The root is `multipart/signed`, and the strict splitter wrote the
    /// stored body as the display of its signed entity, together with the
    /// bundle. Rows without it predate that splitter; their stored body is
    /// never shown under the signature.
    #[serde(default)]
    pub signed_binding: bool,
    /// Header verdicts came through the receiving provider's trust boundary.
    #[serde(default)]
    pub auth_verified: bool,
}

/// The read and star state a provider reports for a message it did not hand
/// over in full, because only flags changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFlagUpdate {
    pub remote_id: String,
    pub is_read: bool,
    pub is_starred: bool,
    /// A cursor that resumes before this message's history record, for a
    /// caller that cannot settle it in this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncBatch {
    pub messages: Vec<MessageEnvelope>,
    /// Flag-only changes for messages that may already be stored. The caller
    /// applies them to stored copies and fetches whatever it does not have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flag_updates: Vec<RemoteFlagUpdate>,
    pub removals: Vec<RemoteMessageRemoval>,
    /// The identity generation of the selected remote folder. IMAP supplies
    /// UIDVALIDITY so folder-scoped UIDs can be persisted safely even when a
    /// sync returns no messages; other providers leave it empty.
    #[serde(default)]
    pub remote_uidvalidity: Option<u32>,
    /// The provider's identity generation changed, so locally cached rows for
    /// this folder must be discarded before ingesting the batch.
    #[serde(default)]
    pub reset_folder: bool,
    /// Request a full presence snapshot after this batch. Providers set this
    /// only when their incremental cursor expired (or flags require it), so an
    /// ordinary poll stays proportional to the changes.
    pub snapshot_required: bool,
    /// A fetch stopped after making progress. Commit its messages and cursor
    /// before reporting the failure so the next sync can retry what remains.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruption: Option<String>,
    pub next: SyncCheckpoint,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteAttachment {
    pub remote_part_id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub size: Option<i64>,
    pub content_id: Option<String>,
    #[serde(default)]
    pub is_inline: bool,
    #[serde(default)]
    pub content_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedAttachment {
    pub filename: Option<String>,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "core/providers/traits/")
)]
pub struct OutgoingAttachment {
    pub filename: String,
    pub mime_type: String,
    /// Base64-encoded content (standard alphabet, no URL-safe).
    pub content_base64: String,
    #[serde(default)]
    pub content_id: Option<String>,
    #[serde(default)]
    pub inline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OutgoingMessage {
    /// Optional override for the From-header (used for aliases / send-as).
    /// When None, providers fall back to the account's primary address.
    pub from_address: Option<String>,
    pub from_name: Option<String>,
    /// Optional Reply-To header. Used when sending as alias to keep replies on the
    /// primary account address.
    pub reply_to: Option<String>,
    /// Bare addresses: the SMTP envelope, crypto recipients and contacts use these.
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    /// Display names for the header only, keyed by lowercased address.
    #[serde(default)]
    pub recipient_names: std::collections::BTreeMap<String, String>,
    pub subject: String,
    pub body: String,
    pub body_html: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub attachments: Vec<OutgoingAttachment>,
    /// Stable Message-ID header for idempotency. Without it, a crash between
    /// provider.send() and the local "sent" bookkeeping would resend the mail.
    /// Set by `build_send_action` and forwarded by all providers verbatim.
    #[serde(default)]
    pub message_id_header: Option<String>,
    /// When set, providers add a `Disposition-Notification-To: <addr>` header
    /// asking the recipient's mail client for a read receipt. Off by default
    /// (privacy-respectful — Spark also has this off by default).
    #[serde(default)]
    pub request_read_receipt_to: Option<String>,
    /// Complete RFC822 message used by pre-send crypto transforms such as S/MIME.
    #[serde(default)]
    pub raw_rfc822_override: Option<String>,
    #[serde(default)]
    pub smime_sign_with_cert_id: Option<String>,
    #[serde(default)]
    pub smime_encrypt_to_recipients: bool,
    /// Id of an unlocked private PGP key to sign with (RFC 3156).
    #[serde(default)]
    pub pgp_sign_with_key_id: Option<String>,
    #[serde(default)]
    pub pgp_encrypt_to_recipients: bool,
    /// RFC 4021 importance. "high" | "normal" | "low"; None sends no header.
    #[serde(default)]
    pub priority: Option<String>,
    /// RFC 3834 `Auto-Submitted` value for mail Satchel sends on its own
    /// (`auto-generated` for a rule's forward), so the receiving side does
    /// not answer or forward it again. None sends no header.
    #[serde(default)]
    pub auto_submitted: Option<String>,
    /// Headers beyond the ones above, in order: Delta Chat's `Chat-*` and
    /// `Autocrypt`. The builder skips names it writes itself.
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
    /// Recipient keys the caller already resolved (Autocrypt peers). When
    /// set, the PGP transform encrypts to these instead of looking keys up.
    #[serde(default)]
    pub recipient_public_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageRef {
    pub remote_id: String,
    pub source_folder: Option<String>,
    /// IMAP UIDs are scoped to this mailbox generation. Other providers have
    /// account-wide message ids and leave this empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uidvalidity: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlagUpdate {
    pub read: Option<bool>,
    pub starred: Option<bool>,
}

/// What a mailbox says about Satchel's keywords.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeywordSupport {
    /// `\*` in PERMANENTFLAGS.
    Allowed,
    /// No `\*`: the server keeps only the flags it lists.
    NotAllowed,
    /// Gmail's IMAP host, where keywords become Gmail labels.
    GmailHost,
}

/// One thread's copies in a workflow marker write.
#[derive(Debug, Clone)]
pub struct MarkerTarget {
    pub refs: Vec<MessageRef>,
    /// Compare-and-clear: only go ahead while the copies still carry this.
    pub expected: Option<WorkflowMarker>,
}

/// What became of one target of a workflow marker write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowMarkerWrite {
    Applied,
    /// No folder of the target took the keywords: a definite refusal, or
    /// the server cannot store markers at all. Never an error.
    Refused,
    /// Compare-and-clear found another marker, or a folder could not be
    /// written this time (a busy or changed mailbox). Nothing recorded.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowMarkerReport {
    /// One entry per target, in order.
    pub targets: Vec<WorkflowMarkerWrite>,
    /// INBOX answered a keyword STORE with a definite refusal: the account
    /// keeps Done and Snooze on the device for a while.
    pub refused_in_inbox: bool,
    /// INBOX accepted a keyword write. A definite refusal in another
    /// chunk takes precedence for the account's retry window.
    pub applied_in_inbox: bool,
}

impl WorkflowMarkerReport {
    /// Nothing written, and no verdict on the account (that comes from the
    /// snapshot, or from a definite STORE refusal).
    pub fn refused(targets: usize) -> Self {
        Self {
            targets: vec![WorkflowMarkerWrite::Refused; targets],
            refused_in_inbox: false,
            applied_in_inbox: false,
        }
    }
}

/// Where a provider records that the server refused the account's
/// credentials. Shared by every clone of the provider, so the sync run that
/// built it can ask afterwards, and later logins of the same run can be
/// skipped instead of repeating a rejected one.
#[derive(Debug, Clone, Default)]
pub struct CredentialRejection(std::sync::Arc<std::sync::Mutex<Option<String>>>);

impl CredentialRejection {
    pub fn record(&self, message: &str) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.get_or_insert_with(|| message.to_string());
    }

    /// The first rejection's message.
    pub fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// What a draft upload wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedDraft {
    pub id: String,
    /// The version of exactly this write, never one read afterwards: that
    /// could hold an edit from elsewhere. `None` when the write did not say.
    pub version: Option<String>,
}

#[async_trait]
pub trait MailProvider: Send + Sync {
    /// Set once the server answered a login with a rejection of the
    /// credentials. Providers without a password login keep `None`.
    fn credential_rejection(&self) -> Option<CredentialRejection> {
        None
    }
    async fn sync_folders(&self) -> SyncResult<Vec<RemoteFolder>>;
    /// `sync_folders`, plus the mailbox quota read on the same connection, so
    /// the quota costs no login of its own. Only the folder list can fail the
    /// call; a quota the server refuses comes back as `QuotaProbe::Failed`.
    /// Providers whose quota needs a scope Satchel does not hold keep this
    /// default.
    async fn sync_folders_with_quota(
        &self,
    ) -> SyncResult<(Vec<RemoteFolder>, super::quota::QuotaProbe)> {
        Ok((
            self.sync_folders().await?,
            super::quota::QuotaProbe::Unsupported,
        ))
    }
    async fn sync_messages(&self, folder: &str, since: SyncCheckpoint) -> SyncResult<SyncBatch>;
    /// Return the current lightweight message state for a folder when the
    /// provider can do so efficiently. This lets incremental sync reconcile
    /// flag changes, moves, and deletions for messages below the new-mail cursor.
    ///
    /// The snapshot carries the generation its remote ids belong to. Dropping
    /// it once let a snapshot from a new IMAP UIDVALIDITY delete every local
    /// message of the folder, because none of the old UIDs was in it.
    async fn sync_message_state_snapshot(
        &self,
        _folder: &str,
    ) -> SyncResult<Option<RemoteMessageStateSnapshot>> {
        Ok(None)
    }
    /// The folder's UIDVALIDITY and UIDNEXT, read without listing messages.
    /// `None`: the provider has no such cursor, or the server gave no UIDVALIDITY.
    async fn folder_uid_cursor(&self, _folder: &str) -> SyncResult<Option<FolderUidCursor>> {
        Ok(None)
    }
    /// UIDs at or above `uid_next` in `folder`, with the generation they were
    /// read under. `None`: the provider cannot answer this cheaply.
    async fn uids_from(
        &self,
        _folder: &str,
        _uid_next: u32,
    ) -> SyncResult<Option<(u32, Vec<String>)>> {
        Ok(None)
    }
    /// `sync_message_state_snapshot`, reading flags only for what changed
    /// since `baseline` when the server can say so. Presence stays complete,
    /// except on the QRESYNC path, where `vanished` names the expunges.
    async fn sync_message_state_snapshot_since(
        &self,
        folder: &str,
        _baseline: Option<FlagBaseline>,
        // UIDs whose flags must be read even if no modseq moved.
        _owed: &[u32],
    ) -> SyncResult<Option<FlagSnapshot>> {
        Ok(self
            .sync_message_state_snapshot(folder)
            .await?
            .map(|snapshot| FlagSnapshot {
                snapshot,
                highest_modseq: None,
                incremental: false,
                vanished: None,
            }))
    }
    /// Resolve an account-wide ID absent from a folder snapshot. `None` is
    /// proof of global deletion, never a transient failure or label removal.
    /// Providers without globally stable IDs must not implement this seam.
    async fn resolve_snapshot_message(
        &self,
        _remote_id: &str,
    ) -> SyncResult<Option<MessageEnvelope>> {
        Err("provider does not support global snapshot resolution".into())
    }
    /// Current read and star state of account-wide ids; one that is gone is
    /// left out.
    async fn fetch_flag_states_by_id(
        &self,
        _remote_ids: &[String],
    ) -> SyncResult<Vec<RemoteFlagUpdate>> {
        Err("provider does not support global flag lookup".into())
    }
    /// Exactly these messages of `folder`, with the folder's generation in
    /// `remote_uidvalidity`. `None`: the provider cannot address single
    /// messages, and the caller falls back to a folder sync.
    async fn fetch_messages_by_remote_ids(
        &self,
        _folder: &str,
        _remote_ids: &[String],
    ) -> SyncResult<Option<SyncBatch>> {
        Ok(None)
    }
    async fn translate_message_ids(
        &self,
        _source_ids: &[String],
    ) -> SyncResult<Vec<RemoteIdTranslation>> {
        Err("provider does not support remote id translation".into())
    }
    async fn send(&self, message: OutgoingMessage) -> SyncResult<()>;

    /// Send and hand back the exact bytes the transport wrote, when it has
    /// them. The Sent copy is taken from here instead of being rebuilt: a
    /// second build produces different boundaries, a different `Date`, and —
    /// for a crypto send — the plaintext the wire form no longer carries.
    async fn send_returning_wire_copy(
        &self,
        message: OutgoingMessage,
    ) -> SyncResult<Option<Vec<u8>>> {
        self.send(message).await?;
        Ok(None)
    }

    /// Whether the server files an accepted submission in Sent itself, so an
    /// APPEND of our own would leave a second copy.
    fn submission_files_sent_copy(&self) -> bool {
        false
    }

    async fn set_flags(&self, messages: &[MessageRef], flags: FlagUpdate) -> SyncResult<()>;
    /// Replace Satchel's Done/Snooze marker on these threads' copies with
    /// `marker`, leaving every other keyword or label alone, in one session.
    /// A server that refuses is reported, not returned as an error: marker
    /// writes must never hold up the account's queue. Providers without a
    /// place for markers keep this default.
    async fn set_workflow_marker(
        &self,
        targets: &[MarkerTarget],
        _marker: &WorkflowMarker,
    ) -> SyncResult<WorkflowMarkerReport> {
        Ok(WorkflowMarkerReport::refused(targets.len()))
    }
    async fn move_messages(&self, messages: &[MessageRef], target: &str) -> SyncResult<()>;
    /// `move_messages`, plus the destination UIDs the server reported in
    /// `COPYUID` (RFC 4315). Providers without UIDs keep this default.
    async fn move_messages_with_receipt(
        &self,
        messages: &[MessageRef],
        target: &str,
    ) -> SyncResult<MoveReceipt> {
        self.move_messages(messages, target).await?;
        Ok(MoveReceipt::default())
    }
    async fn delete_messages(&self, messages: &[MessageRef]) -> SyncResult<()>;

    /// Create a remote folder/label. `path` is the full remote path using the
    /// provider's own separator convention.
    ///
    /// Default is an explicit error rather than a silent no-op: a folder that
    /// exists locally but not remotely would silently swallow moved mail.
    async fn create_folder(&self, _path: &str) -> SyncResult<()> {
        Err("provider does not support creating folders".into())
    }

    async fn rename_folder(&self, _from_path: &str, _to_path: &str) -> SyncResult<()> {
        Err("provider does not support renaming folders".into())
    }

    /// Delete a remote folder. For IMAP the generation must come from the
    /// confirmed local snapshot, and the server must still show an empty leaf.
    async fn delete_folder(&self, _path: &str, _uidvalidity: Option<u32>) -> SyncResult<()> {
        Err("provider does not support deleting folders".into())
    }

    async fn fetch_attachment(
        &self,
        _message: &MessageRef,
        _remote_part_id: &str,
    ) -> SyncResult<FetchedAttachment> {
        Err("provider does not support remote attachment fetch".into())
    }

    /// Append a sent message to the remote Sent folder. SMTP-only providers need
    /// this — the SMTP server doesn't file a copy, so without it sent mail is
    /// invisible in webmail and other clients. API providers (Gmail/Outlook)
    /// file sent mail themselves; the default no-op is correct for them.
    ///
    /// `retry` is true when an earlier attempt may have reached the server.
    async fn append_sent(
        &self,
        _raw_rfc822: &[u8],
        _folder_hint: Option<&str>,
        _retry: bool,
    ) -> SyncResult<()> {
        Ok(())
    }

    /// Append a draft message to the remote drafts folder.
    /// Default impl is a no-op so providers can opt in incrementally.
    async fn save_draft(
        &self,
        _raw_rfc822: &[u8],
        _folder_hint: Option<&str>,
    ) -> SyncResult<Option<String>> {
        Ok(None)
    }

    async fn upsert_draft(
        &self,
        message: OutgoingMessage,
        remote_draft_id: Option<&str>,
        folder_hint: Option<&str>,
    ) -> SyncResult<Option<UploadedDraft>> {
        let raw = crate::email::build::build_rfc822(&message, None, None)?;
        let _ = remote_draft_id;
        let saved = self.save_draft(raw.as_bytes(), folder_hint).await?;
        Ok(saved.map(|id| UploadedDraft { id, version: None }))
    }

    async fn resolve_draft_id(
        &self,
        _message_remote_id: &str,
        _folder_hint: Option<&str>,
    ) -> SyncResult<Option<String>> {
        Ok(None)
    }

    async fn delete_draft(&self, _remote_draft_id: &str) -> SyncResult<()> {
        Ok(())
    }

    /// `delete_draft`, made atomic where the server can refuse a changed
    /// draft itself. A refusal keeps the draft and is not an error.
    async fn delete_draft_if_unchanged(
        &self,
        remote_draft_id: &str,
        _version: Option<&str>,
    ) -> SyncResult<()> {
        self.delete_draft(remote_draft_id).await
    }

    /// A token that changes whenever the server's copy of the draft is edited
    /// (Gmail: its message id; IMAP: `uidvalidity:uid`; Outlook: its etag).
    /// `None` when the provider cannot tell; an empty string when the draft is
    /// gone.
    async fn remote_draft_version(&self, _remote_draft_id: &str) -> SyncResult<Option<String>> {
        Ok(None)
    }

    /// Whether the server still has the draft `remote_draft_id`. Gmail swaps
    /// a draft's message on every update, so a vanished message alone does
    /// not tell a replaced draft from a deleted one. `Err` when unknown.
    async fn remote_draft_exists(&self, _remote_draft_id: &str) -> SyncResult<bool> {
        Err("provider cannot look up drafts by id".into())
    }

    /// The rules the provider runs on the account's mail while Satchel is
    /// closed (Gmail filters, Outlook inbox rules), in the provider's own
    /// JSON. Providers without such rules keep this default.
    async fn list_server_rules(&self) -> SyncResult<Vec<RemoteRule>> {
        Err(SyncError::Permanent(
            "backend.errors.serverRules.unsupported".into(),
        ))
    }

    /// The addresses the provider lets a rule forward to, lower-cased (Gmail's
    /// verified forwarding addresses). Only asked of providers that have them.
    async fn list_forwarding_addresses(&self) -> SyncResult<Vec<String>> {
        Err(SyncError::Permanent(
            "backend.errors.serverRules.unsupported".into(),
        ))
    }

    /// Create one rule from the provider's own JSON; returns its id.
    async fn create_server_rule(
        &self,
        _body: &serde_json::Value,
    ) -> Result<String, RuleCreateError> {
        Err(RuleCreateError::not_created(SyncError::Permanent(
            "backend.errors.serverRules.unsupported".into(),
        )))
    }

    /// One rule by id; `None` when it is gone.
    async fn get_server_rule(&self, _remote_id: &str) -> SyncResult<Option<RemoteRule>> {
        Err(SyncError::Permanent(
            "backend.errors.serverRules.unsupported".into(),
        ))
    }

    /// Delete a rule. A rule that is already gone is not an error. With
    /// `if_match` the provider refuses if the rule changed since
    /// (`backend.errors.serverRules.changed`).
    async fn delete_server_rule(
        &self,
        _remote_id: &str,
        _if_match: Option<&str>,
    ) -> SyncResult<()> {
        Err(SyncError::Permanent(
            "backend.errors.serverRules.unsupported".into(),
        ))
    }

    /// Start a long-lived IDLE loop on the given folder. Returns the join-handle's
    /// inner result; implementations are expected to manage their own reconnect logic.
    /// Default impl is a no-op so providers can opt in (used by IMAP, not Gmail/Outlook).
    async fn idle(&self, _folder: &str, _on_event: IdleCallback) -> SyncResult<()> {
        Ok(())
    }

    /// [`idle`](Self::idle) that also ends cleanly, with `Ok`, once `shutdown`
    /// turns true: the connection gets a bounded DONE and LOGOUT instead of
    /// being dropped mid-command. The default cannot do that and just races.
    async fn idle_until_shutdown(
        &self,
        folder: &str,
        on_event: IdleCallback,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> SyncResult<()> {
        tokio::select! {
            result = self.idle(folder, on_event) => result,
            _ = shutdown.wait_for(|stop| *stop) => Ok(()),
        }
    }
}

pub type IdleCallback = std::sync::Arc<dyn Fn(IdleEvent) + Send + Sync>;

#[derive(Debug, Clone)]
pub enum IdleEvent {
    NewMessages,
    FlagsChanged,
    Expunged,
}

#[cfg(test)]
mod tests {
    use super::{from_mailbox_count, parse_authentication_results, trusted_authentication_results};

    #[test]
    fn counts_the_mailboxes_of_a_from_header() {
        for (raw, want) in [
            ("ann@x.test", Some(1)),
            ("\"Doe, Ann\" <ann@x.test>", Some(1)),
            ("Ann (a, b) <ann@x.test>", Some(1)),
            ("Ann <ann@x.test>, Bob <bob@x.test>", Some(2)),
            ("Team: ann@x.test, bob@x.test;", Some(2)),
            ("Alice Example", None),
            ("", None),
            ("\"unbalanced <a@x.test>", None),
        ] {
            assert_eq!(from_mailbox_count(raw), want, "{raw}");
        }
    }

    #[test]
    fn rejects_sender_authentication_results_and_unknown_receivers() {
        let forged = "attacker.example; spf=pass; dkim=pass; dmarc=pass";
        assert_eq!(
            trusted_authentication_results(forged, "gmail"),
            (None, None, None)
        );
        let forged_provider = "mx.google.com; spf=pass; dkim=pass; dmarc=pass";
        assert_eq!(
            trusted_authentication_results(forged_provider, "mail.example"),
            (None, None, None)
        );
        assert_eq!(
            trusted_authentication_results(forged_provider, "outlook"),
            (None, None, None)
        );
        assert_eq!(
            trusted_authentication_results(
                "protection.outlook.com; spf=pass; dkim=pass; dmarc=pass",
                "outlook",
            ),
            (None, None, None)
        );
    }

    #[test]
    fn ignores_verdicts_in_nested_comments_quotes_and_properties() {
        let attack = r#"mx.google.com; spf=fail (envelope sender dmarc=pass@attacker.example (dkim=pass) escaped \) comment); dkim=none header.d="dmarc=pass"; dmarc=fail"#;
        let (spf, dkim, dmarc) = trusted_authentication_results(attack, "imap.gmail.com");
        assert_eq!(spf.as_deref(), Some("fail"));
        assert_eq!(dkim.as_deref(), Some("none"));
        assert_eq!(dmarc.as_deref(), Some("fail"));
        assert_eq!(parse_authentication_results("mx.google.com; header.dmarc=pass; dmarc=superpass; dkim=probably; spf=pass@evil.example"), (None, None, None));
    }

    #[test]
    fn only_the_topmost_header_is_considered() {
        let headers = "Authentication-Results: attacker.example; dmarc=pass\r\nAuthentication-Results: mx.google.com; dmarc=pass\r\n";
        let value =
            crate::providers::imap::parse_header_value(headers, "Authentication-Results").unwrap();
        assert_eq!(
            trusted_authentication_results(&value, "gmail"),
            (None, None, None)
        );
        let headers = "Authentication-Results: mx.google.com; spf=pass (dmarc=pass@evil.example);\r\n dmarc=fail\r\nAuthentication-Results: attacker.example; dmarc=pass\r\n";
        let value =
            crate::providers::imap::parse_header_value(headers, "Authentication-Results").unwrap();
        assert_eq!(
            trusted_authentication_results(&value, "gmail").2.as_deref(),
            Some("fail")
        );
    }

    #[test]
    fn parses_spf_dkim_and_dmarc_verdicts() {
        let value = "mx.google.com; spf=pass (sender SPF authorized) smtp.mailfrom=example.com; dkim=pass header.d=example.com; dmarc=pass action=none header.from=example.com;";
        let (spf, dkim, dmarc) = parse_authentication_results(value);
        assert_eq!(spf.as_deref(), Some("pass"));
        assert_eq!(dkim.as_deref(), Some("pass"));
        assert_eq!(dmarc.as_deref(), Some("pass"));
    }

    #[test]
    fn parses_fail_verdicts_without_comments() {
        let (spf, dkim, dmarc) = parse_authentication_results(
            "server.example.net; spf=fail (domain of sender does not designate permitted hosts); dkim=temperror; dmarc=fail (p=quarantine)",
        );
        assert_eq!(spf.as_deref(), Some("fail"));
        assert_eq!(dkim.as_deref(), Some("temperror"));
        assert_eq!(dmarc.as_deref(), Some("fail"));
    }

    #[test]
    fn keeps_the_first_verdict_per_mechanism_and_ignores_resampling() {
        let value =
            "hop1; dkim=fail; dmarc=none; spf=neutral; header.dkim=pass (resampled); dmarc=pass";
        let (spf, dkim, dmarc) = parse_authentication_results(value);
        assert_eq!(spf.as_deref(), Some("neutral"));
        assert_eq!(dkim.as_deref(), Some("fail"));
        assert_eq!(dmarc.as_deref(), Some("none"));
    }

    #[test]
    fn returns_nothing_without_mechanism_tokens() {
        let (spf, dkim, dmarc) = parse_authentication_results("none; no signature data");
        assert_eq!(spf, None);
        assert_eq!(dkim, None);
        assert_eq!(dmarc, None);
    }
}
