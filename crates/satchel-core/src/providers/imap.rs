use super::security::MailSecurity;
pub use super::smtp::{send_via_smtp, send_via_smtp_returning_wire_copy, SmtpRuntimeConfig};
use super::traits::{CopiedUid, FlagBaseline, FlagSnapshot, MoveReceipt, UploadedDraft};
use async_imap::extensions::idle::IdleResponse;
use async_imap::imap_proto::{
    types::{
        AttributeValue, Capability, MailboxDatum, MessageSection, NameAttribute, ResponseCode,
        SectionPath, StatusAttribute,
    },
    Response, Status,
};
use async_imap::types::Flag;
use base64::Engine;
use futures::TryStreamExt;
use postroom::SourceId;
use postroom_imap::imap_message_identity;
use postroom_rfc5322::{parse_rfc822 as parse_core_rfc822, EmailMetadata, MimeContext};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::TcpStream;
use tokio::time::{timeout, Duration};
use tokio_rustls::{client::TlsStream, TlsConnector};

use crate::accounts::ProviderConfig;
use crate::email::signed_mime::{self, SignedProtocol};
use crate::providers::tls_trust::{Endpoint, MailProtocol, PinOwner, TlsTarget};
use crate::providers::{
    cursor,
    imap_sessions::{read_with_pool, SessionOutcome, SessionPool, IDLE_SESSION_TTL},
    traits::{
        FetchedAttachment, FlagUpdate, IdleCallback, IdleEvent, MailProvider, MessageEnvelope,
        MessageRef, OutgoingMessage, RemoteAttachment, RemoteFolder, RemoteMessageState, SyncBatch,
        SyncCheckpoint,
    },
};
use crate::sync::errors::{
    SyncError, SyncResult, IMAP_MOVE_COPY_NEEDS_REVIEW, IMAP_MOVE_COPY_REFUSED,
    IMAP_UID_EXPUNGE_UNSUPPORTED,
};
use crate::utils::mime::{
    clean_mailbox_display_name, decode_bytes_with_charset, decode_mime_encoded_words,
    decode_quoted_printable_bytes, decode_rfc2231_segments, decode_rfc2231_value,
    extract_email_address, parse_address_list_tokens, AddressListDecodeStrategy,
};

async fn collect_imap_response<F, S, T>(
    duration: Duration,
    command: F,
    operation: &str,
) -> Result<Vec<T>, String>
where
    F: std::future::Future<Output = Result<S, async_imap::error::Error>>,
    S: futures::TryStream<Ok = T, Error = async_imap::error::Error>,
{
    timeout(duration, async { command.await?.try_collect().await })
        .await
        .map_err(|_| format!("imap {operation} timed out"))?
        .map_err(|error| format!("imap {operation} failed: {error}"))
}

/// Read a complete command response. async-imap's FETCH and SEARCH helpers
/// discard the tagged completion status, which cannot authorize reconciliation.
async fn read_checked_command<T>(
    session: &mut async_imap::Session<T>,
    command: &str,
    mut on_response: impl FnMut(&Response<'_>),
) -> async_imap::error::Result<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::error::{Error, ParseError, ValidateError};

    if let Some(character) = command.chars().find(|c| matches!(c, '\r' | '\n')) {
        return Err(ValidateError(character).into());
    }
    let expected = session.run_command(command).await?;
    while let Some(response) = session.read_response().await? {
        match response.parsed() {
            Response::Done {
                tag,
                status,
                code,
                information,
            } if tag == &expected => {
                return match status {
                    Status::Ok => {
                        on_response(response.parsed());
                        Ok(())
                    }
                    Status::No => Err(Error::No(format!("code: {code:?}, info: {information:?}"))),
                    Status::Bad => {
                        Err(Error::Bad(format!("code: {code:?}, info: {information:?}")))
                    }
                    other => Err(ParseError::Unexpected(format!("{other:?}")).into()),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(Error::ConnectionLost),
            parsed => on_response(parsed),
        }
    }
    Err(Error::ConnectionLost)
}

#[derive(Debug, Default)]
struct SyncFetch {
    message: u32,
    uid: Option<u32>,
    size: Option<u32>,
    raw_flags: Option<Vec<String>>,
    header: Option<Vec<u8>>,
    text: Option<Vec<u8>>,
    internal_date: Option<chrono::DateTime<chrono::Utc>>,
}

impl SyncFetch {
    fn from_response(response: &Response<'_>) -> Option<Self> {
        let Response::Fetch(message, attributes) = response else {
            return None;
        };
        let mut fetch = Self {
            message: *message,
            ..Self::default()
        };
        for value in attributes {
            match value {
                AttributeValue::Uid(value) => fetch.uid = Some(*value),
                AttributeValue::Rfc822Size(value) => fetch.size = Some(*value),
                AttributeValue::Flags(flags) => {
                    fetch.raw_flags = Some(flags.iter().map(ToString::to_string).collect());
                }
                AttributeValue::BodySection {
                    section: Some(SectionPath::Full(MessageSection::Header)),
                    data: Some(bytes),
                    ..
                }
                | AttributeValue::Rfc822Header(Some(bytes)) => fetch.header = Some(bytes.to_vec()),
                AttributeValue::BodySection {
                    section: Some(SectionPath::Full(MessageSection::Text)),
                    data: Some(bytes),
                    ..
                }
                | AttributeValue::Rfc822Text(Some(bytes)) => fetch.text = Some(bytes.to_vec()),
                AttributeValue::InternalDate(date) => {
                    fetch.internal_date =
                        chrono::DateTime::parse_from_str(date, "%d-%b-%Y %H:%M:%S %z")
                            .ok()
                            .map(|date| date.to_utc());
                }
                _ => {}
            }
        }
        Some(fetch)
    }

    fn flags(&self) -> impl Iterator<Item = Flag<'_>> {
        self.raw_flags
            .iter()
            .flatten()
            .map(|flag| Flag::from(flag.as_str()))
    }

    fn header(&self) -> Option<&[u8]> {
        self.header.as_deref()
    }

    fn text(&self) -> Option<&[u8]> {
        self.text.as_deref()
    }
}

async fn checked_fetch<T>(
    session: &mut async_imap::Session<T>,
    command: &str,
) -> async_imap::error::Result<Vec<SyncFetch>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut entries = Vec::new();
    read_checked_command(session, command, |response| {
        entries.extend(SyncFetch::from_response(response));
    })
    .await?;
    Ok(entries)
}

async fn checked_uid_search<T>(
    session: &mut async_imap::Session<T>,
    query: &str,
    duration: Duration,
    operation: &str,
) -> Result<std::collections::HashSet<u32>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut ids = None;
    timeout(
        duration,
        read_checked_command(session, &format!("UID SEARCH {query}"), |response| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = response {
                ids.get_or_insert_with(std::collections::HashSet::new)
                    .extend(found);
            }
        }),
    )
    .await
    .map_err(|_| format!("imap {operation} timed out"))?
    .map_err(|error| format!("imap {operation} failed: {error}"))?;
    ids.ok_or_else(|| format!("imap {operation} returned no SEARCH data"))
}

/// Sorted UIDs at or above `uid_next`, or `None` when the server's answer
/// cannot be decoded (the pinned parser has no ESEARCH). `n:*` always answers
/// with the highest UID even below `n`, hence the filter. Only a decoded
/// empty result is an empty range.
async fn search_uids_from<T>(
    session: &mut async_imap::Session<T>,
    uid_next: u32,
    duration: Duration,
) -> Result<Option<Vec<u32>>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let found = match checked_uid_search(
        session,
        &format!("UID {uid_next}:*"),
        duration,
        "UID SEARCH from UIDNEXT",
    )
    .await
    {
        Ok(found) => found,
        Err(error) if is_unreadable_search(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut uids: Vec<u32> = found.into_iter().filter(|uid| *uid >= uid_next).collect();
    uids.sort_unstable();
    Ok(Some(uids))
}

/// The SEARCH reply could not be read at all: an ESEARCH line the parser
/// rejects, or a tagged OK with no SEARCH data.
fn is_unreadable_search(error: &str) -> bool {
    error.ends_with("returned no SEARCH data") || error.to_ascii_uppercase().contains("\"* ESEARCH")
}

/// APPEND that returns the server's `APPENDUID` (generation and UID), which
/// async-imap's `append` discards.
async fn append_with_uid<T>(
    session: &mut async_imap::Session<T>,
    folder: &str,
    flags: &str,
    raw: &[u8],
) -> async_imap::error::Result<Option<(u32, u32)>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::error::{Error, ParseError, ValidateError};
    use async_imap::imap_proto::types::UidSetMember;
    use tokio::io::AsyncWriteExt;

    if let Some(character) = folder.chars().find(|c| matches!(c, '\r' | '\n')) {
        return Err(ValidateError(character).into());
    }
    let command = format!(
        "APPEND {} {flags} {{{}}}",
        quoted_mailbox(folder),
        raw.len()
    );
    let expected = session.run_command(command).await?;
    let mut sent = false;
    while let Some(response) = session.read_response().await? {
        match response.parsed() {
            Response::Continue { .. } if !sent => {
                let stream = session.get_mut();
                stream.write_all(raw).await?;
                stream.write_all(b"\r\n").await?;
                stream.flush().await?;
                sent = true;
            }
            Response::Done {
                tag,
                status,
                code,
                information,
            } if tag == &expected => {
                return match status {
                    Status::Ok if sent => Ok(match code {
                        Some(ResponseCode::AppendUid(validity, uids)) => match uids.as_slice() {
                            [UidSetMember::Uid(uid)] => Some((*validity, *uid)),
                            _ => None,
                        },
                        _ => None,
                    }),
                    Status::No => Err(Error::No(format!("code: {code:?}, info: {information:?}"))),
                    Status::Bad => {
                        Err(Error::Bad(format!("code: {code:?}, info: {information:?}")))
                    }
                    other => Err(ParseError::Unexpected(format!("{other:?}")).into()),
                };
            }
            Response::Data {
                status: Status::Bye,
                ..
            } => return Err(Error::ConnectionLost),
            _ => {}
        }
    }
    Err(Error::ConnectionLost)
}

/// `COPYUID` answers collected from the responses of one MOVE or COPY of at
/// most `limit` UIDs. A set larger than the request, or sides of unequal
/// size, is discarded before anything is expanded.
fn collect_copyuid<'a>(
    folder: &'a str,
    limit: usize,
    receipt: &'a mut MoveReceipt,
) -> impl FnMut(&Response<'_>) + 'a {
    use async_imap::imap_proto::types::UidSetMember;
    fn count(members: &[UidSetMember]) -> u64 {
        members
            .iter()
            .map(|member| match member {
                UidSetMember::Uid(_) => 1,
                UidSetMember::UidRange(range) => {
                    let (low, high) = (*range.start(), *range.end());
                    u64::from(low.abs_diff(high)) + 1
                }
            })
            .fold(0u64, u64::saturating_add)
    }
    fn expand(members: &[UidSetMember]) -> Vec<u32> {
        members
            .iter()
            .flat_map(|member| match member {
                UidSetMember::Uid(uid) => *uid..=*uid,
                UidSetMember::UidRange(range) => range.clone(),
            })
            .collect()
    }
    // The allowance is the whole command's: several responses together may
    // not name more pairs than the request had UIDs.
    let start = receipt.copies.len();
    let mut seen = 0u64;
    let mut spoiled = false;
    move |response| {
        let code = match response {
            Response::Data { code, .. } | Response::Done { code, .. } => code,
            _ => return,
        };
        if spoiled {
            return;
        }
        if let Some(ResponseCode::CopyUid(uidvalidity, sources, targets)) = code {
            let (source_count, target_count) = (count(sources), count(targets));
            seen = seen.saturating_add(source_count);
            if source_count != target_count || seen > limit as u64 {
                // An inconsistent command's receipt is discarded whole.
                spoiled = true;
                receipt.copies.truncate(start);
                return;
            }
            let (sources, targets) = (expand(sources), expand(targets));
            receipt
                .copies
                .extend(
                    sources
                        .into_iter()
                        .zip(targets)
                        .map(|(source, target)| CopiedUid {
                            source_folder: folder.to_string(),
                            source_uid: source.to_string(),
                            target_uid: target.to_string(),
                            target_uidvalidity: *uidvalidity,
                        }),
                );
        }
    }
}

/// A mailbox name as one quoted IMAP string.
fn quoted_mailbox(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Debug)]
struct ListedMailbox {
    folder: RemoteFolder,
    delimiter: Option<String>,
    selectable: bool,
    has_children: bool,
}

async fn checked_list<T>(
    session: &mut async_imap::Session<T>,
    command: &str,
    duration: Duration,
) -> Result<Vec<ListedMailbox>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut folders = Vec::new();
    timeout(
        duration,
        read_checked_command(session, command, |response| {
            if let Response::MailboxData(MailboxDatum::List {
                name_attributes,
                delimiter,
                name,
            }) = response
            {
                let kind = name_attributes
                    .iter()
                    .find_map(|attribute| match attribute {
                        NameAttribute::Archive => Some("archive"),
                        NameAttribute::Drafts => Some("drafts"),
                        NameAttribute::Junk => Some("spam"),
                        NameAttribute::Sent => Some("sent"),
                        NameAttribute::Trash => Some("trash"),
                        _ => None,
                    });
                let extension = |flag: &str| {
                    name_attributes.iter().any(|attribute| {
                        matches!(attribute, NameAttribute::Extension(name) if name.eq_ignore_ascii_case(flag))
                    })
                };
                folders.push(ListedMailbox {
                    folder: RemoteFolder {
                        id: name.to_string(),
                        name: name.to_string(),
                        kind: kind.map(str::to_string),
                    },
                    delimiter: delimiter.as_ref().map(ToString::to_string),
                    selectable: !name_attributes.contains(&NameAttribute::NoSelect)
                        && !extension(r"\NonExistent"),
                    has_children: extension(r"\HasChildren"),
                });
            }
        }),
    )
    .await
    .map_err(|_| "imap LIST timed out".to_string())?
    .map_err(|error| format!("imap LIST failed: {error}"))?;
    Ok(folders)
}

pub const FOLDER_DELETE_UNVERIFIED: &str = "backend.errors.imapFolderDeleteUnverified";
const FOLDER_DELETE_HAS_CHILDREN: &str = "backend.errors.imapFolderDeleteHasChildren";
const FOLDER_DELETE_HAS_MESSAGES: &str = "backend.errors.imapFolderDeleteHasMessages";
pub(crate) const FOLDER_DELETE_UNCONFIRMED: &str = "backend.errors.imapFolderDeleteUnconfirmed";

/// A folder delete that needs a fresh confirmation rather than a replay.
pub fn folder_delete_requires_confirmation(error: &str) -> bool {
    matches!(
        error,
        FOLDER_DELETE_UNVERIFIED
            | FOLDER_DELETE_HAS_CHILDREN
            | FOLDER_DELETE_HAS_MESSAGES
            | FOLDER_DELETE_UNCONFIRMED
    )
}

async fn delete_empty_mailbox<T>(
    session: &mut async_imap::Session<T>,
    path: &str,
    generation: u32,
) -> SyncResult<()>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    const LIST_ALL: &str = r#"LIST "" "*""#;
    let duration = ImapProvider::op_timeout();
    let unverified = || SyncError::Permanent(FOLDER_DELETE_UNVERIFIED.into());
    // LIST is a pattern match and names can themselves contain wildcards.
    // Test the literal path and descendants using the server's delimiter.
    let listing = checked_list(session, LIST_ALL, duration)
        .await
        .map_err(|error| {
            tracing::debug!(%error, "could not verify IMAP deletion listing");
            unverified()
        })?;
    let mut matching = listing.iter().filter(|entry| entry.folder.id == path);
    let target = matching
        .next()
        .filter(|target| target.selectable && target.folder.kind.is_none())
        .ok_or_else(unverified)?;
    if matching.next().is_some() {
        return Err(unverified());
    }
    let child_prefix = target
        .delimiter
        .as_ref()
        .map(|delimiter| format!("{path}{delimiter}"));
    let is_target_or_descendant = |entry: &ListedMailbox| {
        entry.folder.id == path
            || child_prefix.as_ref().is_some_and(|prefix| {
                entry
                    .folder
                    .id
                    .strip_prefix(prefix)
                    .is_some_and(|rest| !rest.is_empty())
            })
    };
    if target.has_children
        || listing
            .iter()
            .any(|entry| entry.folder.id != path && is_target_or_descendant(entry))
    {
        return Err(SyncError::Permanent(FOLDER_DELETE_HAS_CHILDREN.into()));
    }

    let mailbox = quoted_mailbox(path);
    let status = format!("STATUS {mailbox} (UIDVALIDITY MESSAGES)");
    let mut replies = Vec::new();
    let result = timeout(
        duration,
        read_checked_command(session, &status, |response| {
            if let Response::MailboxData(MailboxDatum::Status { mailbox, status }) = response {
                if mailbox == path {
                    use StatusAttribute::{Messages, UidValidity};
                    replies.push(match status.as_slice() {
                        [UidValidity(validity), Messages(count)]
                        | [Messages(count), UidValidity(validity)] => Some((*validity, *count)),
                        _ => None,
                    });
                }
            }
        }),
    )
    .await;
    let [Some((validity, count))] = replies.as_slice() else {
        return Err(unverified());
    };
    if !matches!(result, Ok(Ok(()))) || *validity != generation {
        return Err(unverified());
    }
    if *count != 0 {
        return Err(SyncError::Permanent(FOLDER_DELETE_HAS_MESSAGES.into()));
    }

    // IMAP has no conditional DELETE. Send it immediately after STATUS to
    // limit the window in which another client can change the mailbox.
    if !matches!(timeout(duration, session.delete(path)).await, Ok(Ok(()))) {
        return Err(SyncError::Permanent(FOLDER_DELETE_UNCONFIRMED.into()));
    }
    // Some servers leave a dangling subscription. Only clean up after an
    // acknowledged DELETE and a fresh listing where the path is still absent.
    if checked_list(session, LIST_ALL, duration)
        .await
        .is_ok_and(|listing| !listing.iter().any(is_target_or_descendant))
    {
        let _ = timeout(duration, session.unsubscribe(path)).await;
    }
    Ok(())
}

async fn collect_sync_fetch<T>(
    session: &mut async_imap::Session<T>,
    duration: Duration,
    command: &str,
    operation: &str,
) -> Result<Vec<SyncFetch>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    timeout(duration, checked_fetch(session, command))
        .await
        .map_err(|_| format!("imap {operation} timed out"))?
        .map_err(|error| format!("imap {operation} failed: {error}"))
}

const SNAPSHOT_FLAG_BATCH: usize = 500;

/// UIDs per mutating command: keeps the line far below servers' limits.
const MAX_UIDS_PER_COMMAND: usize = 1000;

fn state_from_flags(uid: u32, entry: Option<&SyncFetch>) -> RemoteMessageState {
    RemoteMessageState {
        remote_id: uid.to_string(),
        is_read: entry.map(|entry| entry.flags().any(|flag| matches!(flag, Flag::Seen))),
        is_starred: entry.map(|entry| entry.flags().any(|flag| matches!(flag, Flag::Flagged))),
        workflow_marker: entry.map(|entry| workflow_marker_from_flags(entry.flags())),
    }
}

#[cfg(test)]
async fn read_state_snapshot<T>(
    session: &mut async_imap::Session<T>,
    duration: Duration,
    mailbox_size: u32,
) -> Result<Option<Vec<RemoteMessageState>>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    read_state_snapshot_since(session, duration, mailbox_size, None, &[]).await
}

/// `delta` is `(baseline modseq, current HIGHESTMODSEQ)`: UIDs are listed in
/// full (expunges show as absences), flags come only for messages changed
/// since the baseline, and the rest are presence-only states.
async fn read_state_snapshot_since<T>(
    session: &mut async_imap::Session<T>,
    duration: Duration,
    mailbox_size: u32,
    delta: Option<(u64, u64)>,
    owed: &[u32],
) -> Result<Option<Vec<RemoteMessageState>>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    // SEARCH confirms presence once. Subsequent FETCH commands use UIDs so
    // sequence-number shifts between requests cannot make mail disappear.
    // Give the legacy SEARCH line the same per-byte allowance as a body chunk.
    let search_duration = duration
        + Duration::from_secs((u64::from(mailbox_size) * 11).div_ceil(MIN_FETCH_THROUGHPUT));
    let ids = match checked_uid_search(session, "ALL", search_duration, "UID SEARCH ALL").await {
        Ok(ids) => ids,
        // The pinned parser cannot decode ESEARCH from pure IMAP4rev2.
        // Its decoder keeps the unparsed response, so the fallback reconnects.
        Err(error) if is_unreadable_search(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut uids = ids.into_iter().collect::<Vec<_>>();
    uids.sort_unstable();
    if let Some((since, highest)) = delta {
        let mut changed: std::collections::HashMap<_, _> = if highest > since && !uids.is_empty() {
            collect_sync_fetch(
                session,
                duration,
                &format!("UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE {since})"),
                "UID FETCH changed flags",
            )
            .await?
            .into_iter()
            .filter_map(|entry| Some((entry.uid?, entry)))
            .filter(|(_, entry)| entry.raw_flags.is_some())
            .collect()
        } else {
            Default::default()
        };
        // A refused write moved no modseq: read those UIDs' flags directly.
        let present: std::collections::HashSet<u32> = uids.iter().copied().collect();
        let wanted: Vec<u32> = owed
            .iter()
            .copied()
            .filter(|uid| present.contains(uid) && !changed.contains_key(uid))
            .collect();
        changed.extend(fetch_flags_of(session, &wanted, duration).await?);
        return Ok(Some(
            uids.iter()
                .map(|uid| state_from_flags(*uid, changed.get(uid)))
                .collect(),
        ));
    }
    let mut states = Vec::with_capacity(uids.len());
    for batch in uids.chunks(SNAPSHOT_FLAG_BATCH) {
        let uid_set = ImapProvider::uid_set(batch);
        let flags: std::collections::HashMap<_, _> = collect_sync_fetch(
            session,
            duration,
            &format!("UID FETCH {uid_set} (UID FLAGS)"),
            "UID FETCH state snapshot",
        )
        .await?
        .into_iter()
        .filter_map(|entry| Some((entry.uid?, entry)))
        .filter(|(_, entry)| entry.raw_flags.is_some())
        .collect();
        for uid in batch {
            states.push(state_from_flags(*uid, flags.get(uid)));
        }
    }
    Ok(Some(states))
}

/// The flags of exactly `uids`, in bounded batches.
async fn fetch_flags_of<T>(
    session: &mut async_imap::Session<T>,
    uids: &[u32],
    duration: Duration,
) -> Result<std::collections::HashMap<u32, SyncFetch>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut found = std::collections::HashMap::new();
    for batch in uids.chunks(SNAPSHOT_FLAG_BATCH) {
        let uid_set = ImapProvider::uid_set(batch);
        let entries = collect_sync_fetch(
            session,
            duration,
            &format!("UID FETCH {uid_set} (UID FLAGS)"),
            "UID FETCH owed flags",
        )
        .await?;
        found.extend(
            entries
                .into_iter()
                .filter_map(|entry| Some((entry.uid?, entry)))
                .filter(|(_, entry)| entry.raw_flags.is_some()),
        );
    }
    Ok(found)
}

/// What `SELECT (QRESYNC ...)` reported since the baseline.
#[derive(Debug, Default)]
struct QresyncRead {
    exists: u32,
    uidvalidity: Option<u32>,
    highest_modseq: Option<u64>,
    permanent_flags: Vec<String>,
    /// Expunged since the baseline (`VANISHED (EARLIER)`).
    vanished: Vec<std::ops::RangeInclusive<u32>>,
    /// Messages whose flags changed since the baseline.
    changed: std::collections::HashMap<u32, SyncFetch>,
}

/// Resume a folder from `baseline` in one round trip (RFC 7162): the server
/// lists what vanished and what changed instead of every UID. Returns `None`
/// when the folder is another generation, so the caller reads it in full.
async fn select_qresync<T>(
    session: &mut async_imap::Session<T>,
    folder: &str,
    baseline: FlagBaseline,
    duration: Duration,
) -> Result<Option<QresyncRead>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    use async_imap::imap_proto::types::MailboxDatum;
    timeout(
        duration,
        read_checked_command(session, "ENABLE QRESYNC", |_| {}),
    )
    .await
    .map_err(|_| "imap ENABLE QRESYNC timed out".to_string())?
    .map_err(|error| format!("imap ENABLE QRESYNC failed: {error}"))?;
    let mut read = QresyncRead::default();
    let command = format!(
        "SELECT {} (QRESYNC ({} {}))",
        quoted_mailbox(folder),
        baseline.uidvalidity,
        baseline.modseq
    );
    timeout(
        duration,
        read_checked_command(session, &command, |response| match response {
            Response::Vanished { uids, .. } => {
                // Either end may come first (`43:41`); keep the ranges whole.
                read.vanished.extend(uids.iter().map(|range| {
                    let (a, b) = (*range.start(), *range.end());
                    a.min(b)..=a.max(b)
                }));
            }
            Response::Fetch(..) => {
                if let Some(entry) = SyncFetch::from_response(response) {
                    if let Some(uid) = entry.uid.filter(|_| entry.raw_flags.is_some()) {
                        read.changed.insert(uid, entry);
                    }
                }
            }
            Response::MailboxData(MailboxDatum::Exists(count)) => read.exists = *count,
            Response::Data {
                code: Some(code), ..
            } => match code {
                ResponseCode::UidValidity(value) => read.uidvalidity = Some(*value),
                ResponseCode::HighestModSeq(value) => read.highest_modseq = Some(*value),
                ResponseCode::PermanentFlags(flags) => {
                    read.permanent_flags = flags.iter().map(ToString::to_string).collect();
                }
                _ => {}
            },
            _ => {}
        }),
    )
    .await
    .map_err(|_| format!("imap SELECT {folder} timed out"))?
    .map_err(|error| format!("imap SELECT {folder} failed: {error}"))?;
    // A lower modseq means the counter was reset: nothing here is a delta.
    Ok((read.uidvalidity == Some(baseline.uidvalidity)
        && read
            .highest_modseq
            .is_some_and(|value| value >= baseline.modseq))
    .then_some(read))
}

/// A sequence-number fallback for servers whose SEARCH reply cannot be read.
/// Abort the entire snapshot if the server reports an expunge or a new
/// generation, or if a batch is missing any of its ordered UIDs.
async fn read_sequence_state_snapshot<T>(
    session: &mut async_imap::Session<T>,
    duration: Duration,
    mailbox_size: u32,
    uidvalidity: u32,
) -> Result<Vec<RemoteMessageState>, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut states = Vec::new();
    let mut last_uid = 0;
    for first in (1..=mailbox_size.max(1)).step_by(SNAPSHOT_FLAG_BATCH) {
        let last = mailbox_size.min(first.saturating_add(SNAPSHOT_FLAG_BATCH as u32 - 1));
        let command = if mailbox_size == 0 {
            "UID FETCH 1:* (UID FLAGS)".to_string()
        } else {
            format!("FETCH {first}:{last} (UID FLAGS)")
        };
        let mut entries = std::collections::BTreeMap::new();
        let mut changed = false;
        timeout(
            duration,
            read_checked_command(session, &command, |response| match response {
                Response::Expunge(_) | Response::Vanished { .. } => changed = true,
                Response::Data {
                    code: Some(ResponseCode::UidValidity(found)),
                    ..
                }
                | Response::Done {
                    code: Some(ResponseCode::UidValidity(found)),
                    ..
                } => {
                    changed |= *found != uidvalidity;
                }
                Response::MailboxData(MailboxDatum::Exists(found)) => {
                    changed |= *found < mailbox_size
                }
                Response::Fetch(_, _) if mailbox_size == 0 => changed = true,
                Response::Fetch(sequence, _) if (first..=last).contains(sequence) => {
                    if let Some(entry) = SyncFetch::from_response(response)
                        .filter(|entry| entry.uid.is_some() && entry.raw_flags.is_some())
                    {
                        entries.insert(*sequence, entry);
                    }
                }
                _ => {}
            }),
        )
        .await
        .map_err(|_| "imap FETCH state snapshot timed out".to_string())?
        .map_err(|error| format!("imap FETCH state snapshot failed: {error}"))?;
        if changed || entries.len() != (last.saturating_sub(first - 1)) as usize {
            return Err("imap mailbox changed during its state snapshot".into());
        }
        for entry in entries.values() {
            let Some(uid) = entry.uid.filter(|uid| *uid > last_uid) else {
                return Err("imap state snapshot is missing ordered UIDs".into());
            };
            states.push(state_from_flags(uid, Some(entry)));
            last_uid = uid;
        }
    }
    Ok(states)
}

type ImapSession = async_imap::Session<TlsStream<TcpStream>>;

/// Idle sessions for reads (bodies, sources, attachment parts), per account.
static READ_SESSIONS: std::sync::LazyLock<Arc<SessionPool<ImapSession>>> =
    std::sync::LazyLock::new(|| Arc::new(SessionPool::new(IDLE_SESSION_TTL)));

async fn close_session(mut session: ImapSession) {
    let _ = timeout(ImapProvider::op_timeout(), session.logout()).await;
}

fn read_generation_error(key: &str, folder: &str) -> String {
    serde_json::json!({"key": key, "params": {"folder": folder}}).to_string()
}

async fn select_read_folder<T>(
    session: &mut async_imap::Session<T>,
    folder: &str,
    expected_uidvalidity: Option<u32>,
) -> Result<(), String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let Some(expected) = expected_uidvalidity.filter(|value| *value != 0) else {
        return Err(read_generation_error(
            "backend.errors.imapUidValidityMissing",
            folder,
        ));
    };
    match timeout(ImapProvider::op_timeout(), session.select(folder)).await {
        Err(_) => Err(format!("imap SELECT {folder} timed out")),
        Ok(Err(err)) => Err(format!("imap SELECT {folder} failed: {err}")),
        Ok(Ok(mailbox)) => {
            if mailbox.uid_validity == Some(expected) {
                Ok(())
            } else {
                Err(read_generation_error(
                    "backend.errors.imapUidValidityChanged",
                    folder,
                ))
            }
        }
    }
}

/// SELECT `folder` and fetch `query` for one UID on a borrowed session.
///
/// `Ok(None)` means the server answered and has no such message: the session
/// is fine and goes back. Any protocol or timeout error drops it.
async fn fetch_one_on_session<T>(
    mut session: async_imap::Session<T>,
    folder: &str,
    uid: &str,
    query: &str,
    operation: &str,
    expected_uidvalidity: Option<u32>,
) -> SessionOutcome<async_imap::Session<T>, Option<async_imap::types::Fetch>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    if let Err(error) = select_read_folder(&mut session, folder, expected_uidvalidity).await {
        return (None, Err(error));
    }
    fetch_selected_on_session(session, uid, query, operation).await
}

async fn fetch_selected_on_session<T>(
    mut session: async_imap::Session<T>,
    uid: &str,
    query: &str,
    operation: &str,
) -> SessionOutcome<async_imap::Session<T>, Option<async_imap::types::Fetch>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    match collect_imap_response(
        ImapProvider::op_timeout(),
        session.uid_fetch(uid, query),
        operation,
    )
    .await
    {
        Ok(mut fetched) => (Some(session), Ok(fetched.pop())),
        Err(error) => (None, Err(error)),
    }
}

async fn attachment_parts_on_session<T>(
    mut session: async_imap::Session<T>,
    key: &AttachmentCacheKey,
) -> SessionOutcome<async_imap::Session<T>, Arc<Vec<ParsedAttachment>>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    // Validate even a cache hit: the server may have reset since the last read.
    if let Err(error) = select_read_folder(&mut session, &key.folder, key.uidvalidity).await {
        return (None, Err(error));
    }
    if let Some(parts) = cached_attachment_parts(key, Instant::now()) {
        return (Some(session), Ok(parts));
    }
    let parts = ImapProvider::attachment_parts(key, || async {
        let mut entries = collect_imap_response(
            ImapProvider::op_timeout(),
            session.uid_fetch(&key.remote_id, "(BODY.PEEK[HEADER] BODY.PEEK[TEXT])"),
            "UID FETCH attachment",
        )
        .await?;
        let entry = entries
            .pop()
            .ok_or_else(|| "imap attachment message not found".to_string())?;
        let header = entry
            .header()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default();
        let content_type = parse_header_value(&header, "Content-Type")
            .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
        let transfer_encoding = parse_header_value(&header, "Content-Transfer-Encoding")
            .unwrap_or_else(|| "8bit".to_string());
        Ok(parse_attachments_from_body(
            &content_type,
            &transfer_encoding,
            entry.text().unwrap_or_default(),
        ))
    })
    .await;
    match parts {
        Ok(parts) => (Some(session), Ok(parts)),
        Err(error) => (None, Err(error.to_string())),
    }
}

/// One message body, header plus text, on a borrowed session.
pub(crate) async fn fetch_body_on_session<T>(
    session: async_imap::Session<T>,
    folder: String,
    uid: String,
    expected_uidvalidity: Option<u32>,
) -> SessionOutcome<async_imap::Session<T>, ParsedBody>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let (session, fetched) = fetch_one_on_session(
        session,
        &folder,
        &uid,
        "(BODY.PEEK[HEADER] BODY.PEEK[TEXT])",
        "UID FETCH body",
        expected_uidvalidity,
    )
    .await;
    let parsed = fetched.and_then(|entry| {
        let entry = entry.ok_or_else(|| "imap message not found on the server".to_string())?;
        let header = entry
            .header()
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default();
        Ok(parse_message_body(&header, entry.text()))
    });
    (session, parsed)
}

#[derive(Clone, Deserialize)]
struct FlatImapConfig {
    host: String,
    port: Option<u16>,
    tls: Option<bool>,
    security: Option<MailSecurity>,
    username: Option<String>,
    password: Option<String>,
    smtp: Option<FlatSmtpConfig>,
    smtp_host: Option<String>,
    smtp_port: Option<u16>,
    smtp_tls: Option<bool>,
    smtp_security: Option<MailSecurity>,
    smtp_username: Option<String>,
    smtp_password: Option<String>,
    smtp_from: Option<String>,
    smtp_from_address: Option<String>,
}
crate::impl_redacted_debug!(FlatImapConfig { host, port, tls, security, username, smtp, smtp_host, smtp_port, smtp_tls, smtp_security, smtp_username, smtp_from, smtp_from_address; secret: password, smtp_password });

#[derive(Debug, Serialize, Deserialize)]
struct ImapDraftRef {
    folder: String,
    id: String,
}

pub(crate) fn encode_imap_draft_ref(folder: &str, id: &str) -> String {
    serde_json::to_string(&ImapDraftRef {
        folder: folder.to_string(),
        id: id.to_string(),
    })
    .unwrap_or_else(|_| id.to_string())
}

fn decode_imap_draft_ref(value: &str) -> Option<ImapDraftRef> {
    serde_json::from_str(value).ok()
}

fn is_numeric_imap_uid(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn permanent_imap_error(key: &str, folder: &str) -> SyncError {
    SyncError::Permanent(serde_json::json!({"key": key, "params": {"folder": folder}}).to_string())
}

fn is_missing_namespace_error(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    (error.contains("nonexistent namespace") && error.contains("inbox"))
        || error.contains("should probably be prefixed with: inbox")
}

fn inbox_scoped_folder_path(
    inbox_name: &str,
    delimiter: Option<&str>,
    path: &str,
) -> Option<String> {
    let inbox_name = inbox_name.trim();
    let delimiter = delimiter?.trim();
    let path = path.trim();
    if inbox_name.is_empty() || delimiter.is_empty() || path.is_empty() {
        return None;
    }

    let prefix = format!("{inbox_name}{delimiter}");
    if path.eq_ignore_ascii_case(inbox_name)
        || path
            .get(..prefix.len())
            .is_some_and(|value| value.eq_ignore_ascii_case(&prefix))
    {
        return None;
    }
    Some(format!("{prefix}{path}"))
}

fn namespace_retry_folder(
    error: &str,
    inbox_name: &str,
    delimiter: Option<&str>,
    path: &str,
) -> Option<String> {
    is_missing_namespace_error(error)
        .then(|| inbox_scoped_folder_path(inbox_name, delimiter, path))
        .flatten()
}

#[derive(Clone, Deserialize, Default)]
struct FlatSmtpConfig {
    host: Option<String>,
    port: Option<u16>,
    tls: Option<bool>,
    security: Option<MailSecurity>,
    username: Option<String>,
    password: Option<String>,
    from: Option<String>,
    from_address: Option<String>,
    sent_copy: Option<SentCopyMode>,
    plaintext_test_server: Option<bool>,
}
crate::impl_redacted_debug!(FlatSmtpConfig { host, port, tls, security, username, from, from_address, sent_copy, plaintext_test_server; secret: password });

#[derive(Debug, Clone, Deserialize)]
struct NestedImapConfig {
    imap: Option<FlatImapConfig>,
    smtp: Option<FlatSmtpConfig>,
}

#[derive(Clone)]
pub struct ImapRuntimeConfig {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// Resolved from the stored `security`, else from the port.
    pub security: MailSecurity,
    pub username: String,
    pub password: String,
    pub smtp: SmtpRuntimeConfig,
    pub sent_copy: SentCopyMode,
    pub pin_owner: Option<PinOwner>,
}

/// Who files the Sent copy of a mail submitted over SMTP.
///
/// Stored as `smtp.sent_copy` in the account config; absent means `auto`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/providers/"))]
#[serde(rename_all = "snake_case")]
pub enum SentCopyMode {
    /// Decided from the submission host and login.
    #[default]
    Auto,
    /// Always APPEND our own copy.
    Append,
    /// Never: the server files it.
    Skip,
}
crate::impl_redacted_debug!(ImapRuntimeConfig { host, port, tls, security, username, smtp, sent_copy, pin_owner; secret: password });

#[derive(Debug, Clone, Default)]
pub struct ImapProvider {
    pub config: Option<ImapRuntimeConfig>,
    /// How far back history is kept with its body, in days. `None` keeps all.
    pub body_window_days: Option<u32>,
    rejection: super::traits::CredentialRejection,
    idle_gauge: Option<IdleGauge>,
}

/// Counts the IDLE connections that still owe their server a LOGOUT.
#[derive(Debug, Clone, Default)]
pub struct IdleGauge(Arc<std::sync::atomic::AtomicUsize>);

impl IdleGauge {
    pub fn is_idle(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) == 0
    }

    /// One connection counts until the returned guard drops.
    pub fn open(&self) -> IdleConnection {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        IdleConnection(self.clone())
    }
}

pub struct IdleConnection(IdleGauge);

impl Drop for IdleConnection {
    fn drop(&mut self) {
        (self.0).0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How much history a fresh account keeps in full.
///
/// Thirty days because that is what Gmail for Android and Outlook Mobile both
/// default to — Outlook will not go past ninety at all. A mailbox stored whole
/// costs what a mailbox costs and a phone has other uses for the space, so it
/// keeps a month and fetches anything older when it is opened. A desktop keeps
/// everything, which is what makes offline search over years of mail worth
/// having in the first place.
fn default_body_window_days() -> Option<u32> {
    #[cfg(mobile)]
    {
        Some(30)
    }
    #[cfg(not(mobile))]
    {
        None
    }
}

/// Read the per-account override, where 0 means "keep everything".
fn configured_body_window_days(config_json: &str) -> Option<u32> {
    let configured = serde_json::from_str::<serde_json::Value>(config_json)
        .ok()
        .and_then(|value| value.get("body_window_days")?.as_u64());
    match configured {
        Some(0) => None,
        Some(days) => Some(days.min(u64::from(u32::MAX)) as u32),
        None => default_body_window_days(),
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct ImapCursorState {
    #[serde(default)]
    high_uid: u32,
    #[serde(default)]
    high_seq: u32,
    #[serde(default)]
    backfill_next_seq: u32,
    #[serde(default)]
    backfill_total_seq: u32,
    /// New messages the last run listed above `high_uid` but left for the next
    /// one, because they did not fit into its fetch budget or a chunk broke
    /// off. Counted as pending work so the caller comes back soon.
    #[serde(default)]
    incremental_pending: u32,
    #[serde(default)]
    format_version: u8,
    /// UIDVALIDITY of the mailbox this cursor belongs to. When the server reports
    /// a different value, every stored UID is void (RFC 3501) and the folder must
    /// be resynced from scratch. 0 = unknown (cursor written before this field).
    #[serde(default)]
    uidvalidity: u32,
}

type ParsedCursorState = cursor::ParsedCursor<ImapCursorState>;

/// What the known UIDVALIDITY generations say about a stored UID anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationDecision {
    /// A recorded generation matches the server's: stored UIDs stay meaningful.
    Continue,
    /// A recorded generation differs from the server's: every stored UID is
    /// void (RFC 3501) and the folder is refetched from scratch.
    Reset,
    /// The anchor has no verified generation. Refetch through the window
    /// and backfill without deleting data already in the current generation.
    WindowOnly,
}

/// Decide what a folder's stored UID anchor is worth.
///
/// The folder generation belongs to the stored rows. It can be newer than
/// the cursor when ingest committed some rows but could not advance the cursor.
pub fn imap_generation_decision(
    cursor_uidvalidity: u32,
    db_uidvalidity: Option<u32>,
    server_uidvalidity: u32,
) -> GenerationDecision {
    match db_uidvalidity.filter(|value| *value != 0) {
        Some(known) if known != server_uidvalidity => GenerationDecision::Reset,
        Some(_) if cursor_uidvalidity != 0 && cursor_uidvalidity != server_uidvalidity => {
            GenerationDecision::WindowOnly
        }
        Some(_) => GenerationDecision::Continue,
        None if cursor_uidvalidity == 0 => GenerationDecision::WindowOnly,
        None if cursor_uidvalidity != server_uidvalidity => GenerationDecision::Reset,
        None => GenerationDecision::Continue,
    }
}

/// Where the backfill has to pick up, if it has to at all.
///
/// Without a UID anchor a run only ever sees the tail window, and every older
/// message has to come in through the backfill. A fresh folder, a legacy
/// `seq:` cursor and a cursor whose UID never arrived are the same case, so
/// the anchor — not the cursor's provenance — is what decides.
fn backfill_resume_seq(since_uid: u32, backfill_next_seq: u32, tail_start: u32) -> Option<u32> {
    (since_uid == 0 && backfill_next_seq == 0 && tail_start > 1).then(|| tail_start - 1)
}

/// Inbound context, kept outside the provider cursor so even a missing or
/// legacy cursor can carry the database generation without changing its meaning.
#[derive(serde::Serialize, serde::Deserialize)]
struct ImapCheckpoint {
    cursor: Option<String>,
    // Older persisted cursors can contain db_uidvalidity: 0. Only a known
    // folder generation can identify this transient wrapper.
    db_uidvalidity: NonZeroU32,
}

pub fn imap_checkpoint(cursor: Option<String>, db_uidvalidity: Option<u32>) -> SyncCheckpoint {
    match db_uidvalidity.and_then(NonZeroU32::new) {
        Some(db_uidvalidity) => SyncCheckpoint {
            cursor: Some(
                serde_json::to_string(&ImapCheckpoint {
                    cursor,
                    db_uidvalidity,
                })
                .expect("IMAP checkpoint has only JSON scalars"),
            ),
        },
        None => SyncCheckpoint { cursor },
    }
}

/// History backfill can continue after the new-mail cutoff has caught up.
pub fn imap_incremental_complete(cursor: &str) -> bool {
    serde_json::from_str::<ImapCursorState>(cursor)
        .is_ok_and(|state| state.incremental_pending == 0)
}

#[derive(Debug)]
struct UidMutationGroup {
    expected_uidvalidity: u32,
    uids: Vec<u32>,
}

impl UidMutationGroup {
    fn validate_generation(&self, folder: &str, selected: Option<u32>) -> SyncResult<()> {
        match selected.filter(|value| *value != 0) {
            Some(current) if current == self.expected_uidvalidity => Ok(()),
            Some(_) => Err(permanent_imap_error(
                "backend.errors.imapUidValidityChanged",
                folder,
            )),
            None => Err(permanent_imap_error(
                "backend.errors.imapUidValidityMissing",
                folder,
            )),
        }
    }
}

impl ImapProvider {
    async fn inbox_namespace(
        session: &mut async_imap::Session<TlsStream<TcpStream>>,
    ) -> Option<(String, Option<String>)> {
        checked_list(session, r#"LIST "" "INBOX""#, Self::op_timeout())
            .await
            .ok()?
            .into_iter()
            .find(|entry| entry.folder.name.eq_ignore_ascii_case("INBOX"))
            .map(|entry| (entry.folder.name, entry.delimiter))
    }

    async fn select_draft_folder(
        session: &mut async_imap::Session<TlsStream<TcpStream>>,
        folder: &str,
    ) -> Result<String, String> {
        let select_result = timeout(Self::op_timeout(), session.select(folder))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?;
        if let Err(err) = select_result {
            let original_error = format!("imap SELECT {folder} failed: {err}");
            if !is_missing_namespace_error(&original_error) {
                return Err(original_error);
            }

            let inbox = Self::inbox_namespace(session).await;
            let Some(fallback) = inbox.as_ref().and_then(|(name, delimiter)| {
                namespace_retry_folder(&original_error, name, delimiter.as_deref(), folder)
            }) else {
                return Err(original_error);
            };

            timeout(Self::op_timeout(), session.select(fallback.as_str()))
                .await
                .map_err(|_| format!("imap SELECT {fallback} timed out"))?
                .map_err(|err| format!("imap SELECT {fallback} failed: {err}"))?;
            return Ok(fallback);
        }

        Ok(folder.to_string())
    }

    /// Fetch one history page. Headers and sizes are cheap enough to list
    /// together. The byte budget then decides how far to walk back this run.
    async fn fetch_backfill_page<T>(
        session: &mut async_imap::Session<T>,
        start: u32,
        end: u32,
        body_cutoff: Option<chrono::DateTime<chrono::Utc>>,
        limits: FetchLimits,
    ) -> Result<(Vec<SyncFetch>, u32), String>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mut headers = collect_sync_fetch(
            session,
            Self::op_timeout(),
            &format!("FETCH {start}:{end} (UID RFC822.SIZE FLAGS INTERNALDATE BODY.PEEK[HEADER])"),
            "BACKFILL headers",
        )
        .await?;
        headers.retain(|entry| (start..=end).contains(&entry.message) && entry.header.is_some());
        headers.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.message));
        let arrival = chrono::Utc::now();
        let wants_body = |entry: &SyncFetch| {
            body_cutoff.is_none_or(|cutoff| {
                let header = entry
                    .header()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default();
                chrono::DateTime::parse_from_rfc3339(&parse_message_date(
                    &header,
                    entry.internal_date,
                    arrival,
                ))
                .map_or(true, |date| date >= cutoff)
            })
        };
        let wanted: Vec<_> = headers
            .iter()
            .filter_map(|entry| {
                let uid = entry.uid.filter(|uid| *uid != 0)?;
                wants_body(entry).then_some(ListedMessage {
                    uid,
                    seq: entry.message,
                    // Without a size, give this body a chunk of its own.
                    size: entry.size.map_or(limits.run_bytes, u64::from).max(1),
                })
            })
            .collect();
        let plan = plan_fetch(&wanted, limits);
        let mut by_uid = std::collections::HashMap::new();
        for chunk in &plan.chunks {
            let uids = chunk.iter().map(|entry| entry.uid).collect::<Vec<_>>();
            let bodies = collect_sync_fetch(
                session,
                chunk_timeout(Self::op_timeout(), chunk),
                &format!("UID FETCH {} (UID BODY.PEEK[TEXT])", Self::uid_set(&uids)),
                "BACKFILL body",
            )
            .await?;
            by_uid.extend(
                bodies
                    .into_iter()
                    .filter_map(|body| Some((body.uid?, body.text?))),
            );
        }
        let next = wanted
            .get(wanted.len() - plan.deferred)
            .map_or(start - 1, |entry| entry.seq);
        headers.retain(|entry| entry.message > next);
        for entry in &mut headers {
            entry.text = entry.uid.and_then(|uid| by_uid.remove(&uid));
        }
        headers.reverse();
        Ok((headers, next))
    }

    /// The oldest date whose body is still stored, if history is bounded.
    fn body_cutoff(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        let days = self.body_window_days?;
        Some(chrono::Utc::now() - chrono::Duration::days(i64::from(days)))
    }

    /// Fetch the body of one message that was stored without one.
    ///
    /// Subject, sender, date and threading are already right in the database —
    /// they came from the header the sync did keep. Only the body is missing,
    /// so only the body is asked for, and the caller writes it into the row
    /// that already exists rather than ingesting a second copy.
    pub async fn fetch_message_body(&self, message: &MessageRef) -> Result<ParsedBody, String> {
        let folder = message.source_folder.as_deref().unwrap_or("INBOX");
        if message
            .source_uidvalidity
            .filter(|value| *value != 0)
            .is_none()
        {
            return Err(read_generation_error(
                "backend.errors.imapUidValidityMissing",
                folder,
            ));
        }
        read_with_pool(
            &READ_SESSIONS,
            &self.session_key(),
            || self.login_session(),
            |session| {
                fetch_body_on_session(
                    session,
                    folder.to_string(),
                    message.remote_id.clone(),
                    message.source_uidvalidity,
                )
            },
            close_session,
        )
        .await
    }

    /// Which pooled sessions may serve this provider: same server, same login,
    /// and the same owner of the pinned certificates. Two accounts that share a
    /// login on a local server each have to be trusted on their own.
    fn session_key(&self) -> String {
        self.config
            .as_ref()
            .map(|config| {
                let owner = match &config.pin_owner {
                    Some(PinOwner::Account(id)) => format!("account:{id}"),
                    Some(PinOwner::Setup(id)) => format!("setup:{id}"),
                    None => String::new(),
                };
                format!(
                    "{}:{}/{}#{owner}",
                    config.host, config.port, config.username
                )
            })
            .unwrap_or_default()
    }

    /// Fetch one complete RFC 822 message without marking it as read.
    ///
    /// This stays separate from body hydration: callers that inspect source or
    /// repair cryptographic metadata need the exact headers, MIME boundaries
    /// and transfer encodings, not the decoded display body.
    pub async fn fetch_raw_message(&self, message: &MessageRef) -> Result<Vec<u8>, String> {
        if message
            .source_uidvalidity
            .filter(|value| *value != 0)
            .is_none()
        {
            return Err(read_generation_error(
                "backend.errors.imapUidValidityMissing",
                message.source_folder.as_deref().unwrap_or("INBOX"),
            ));
        }
        let folder = message.source_folder.as_deref().unwrap_or("INBOX");
        read_with_pool(
            &READ_SESSIONS,
            &self.session_key(),
            || self.login_session(),
            |session| async move {
                let (session, fetched) = fetch_one_on_session(
                    session,
                    folder,
                    &message.remote_id,
                    "(BODY.PEEK[])",
                    "UID FETCH source",
                    message.source_uidvalidity,
                )
                .await;
                let raw = fetched.and_then(|entry| {
                    entry
                        .and_then(|entry| entry.body().map(<[u8]>::to_vec))
                        .ok_or_else(|| "imap message source not found on the server".to_string())
                });
                (session, raw)
            },
            close_session,
        )
        .await
    }

    /// Identifies a message's parsed parts across provider instances.
    ///
    /// Each attachment used to build its own provider, so the cache has to live
    /// outside them; the account fields keep two accounts' UID 42 apart.
    fn attachment_cache_key(&self, folder: &str, message: &MessageRef) -> AttachmentCacheKey {
        AttachmentCacheKey {
            account: self.session_key(),
            folder: folder.to_string(),
            // A UID identifies a message only within one UIDVALIDITY.
            uidvalidity: message.source_uidvalidity,
            remote_id: message.remote_id.clone(),
        }
    }

    /// Every attachment part of a message, downloaded and decoded at most once.
    ///
    /// The caller used to fetch the whole message and decode every part to keep
    /// one: opening five attachments downloaded all five five times over, and a
    /// newsletter with ten inline images made one sync run fetch the same body
    /// ten times.
    async fn attachment_parts<F, Fut>(
        key: &AttachmentCacheKey,
        load: F,
    ) -> crate::sync::errors::SyncResult<Arc<Vec<ParsedAttachment>>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = crate::sync::errors::SyncResult<Vec<ParsedAttachment>>>,
    {
        if let Some(parts) = cached_attachment_parts(key, Instant::now()) {
            return Ok(parts);
        }
        let parts = Arc::new(load().await?);
        store_attachment_parts(key, &parts, Instant::now());
        Ok(parts)
    }

    // v5 replays envelopes to establish each message's saved UIDVALIDITY.
    // Legacy rows cannot adopt a folder's current generation without a fetch.
    const CURSOR_FORMAT_VERSION: u8 = 5;

    fn prepare_envelope_repair(state: &mut ImapCursorState, has_cursor: bool, exists: u32) {
        if has_cursor && state.format_version < Self::CURSOR_FORMAT_VERSION {
            // Include already-synced messages even if an older backfill was
            // still in progress. None of them has a saved generation yet.
            state.backfill_next_seq = exists;
            state.backfill_total_seq = exists;
        }
    }

    fn op_timeout() -> Duration {
        let secs = std::env::var("SATCHEL_IMAP_TIMEOUT_SECS")
            .ok()
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(20);
        Duration::from_secs(secs)
    }

    fn sync_all_folders() -> bool {
        match std::env::var("SATCHEL_IMAP_SYNC_ALL_FOLDERS")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("0" | "false" | "no" | "off") => false,
            Some(_) => true,
            None => true,
        }
    }

    fn initial_window() -> u32 {
        std::env::var("SATCHEL_IMAP_INITIAL_WINDOW")
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(100)
    }

    fn backfill_window(remaining: u32) -> u32 {
        if let Some(override_window) = std::env::var("SATCHEL_IMAP_BACKFILL_WINDOW")
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
            .filter(|value| *value > 0)
        {
            return override_window.min(2_000);
        }

        if remaining > 20_000 {
            1_000
        } else if remaining > 10_000 {
            800
        } else if remaining > 5_000 {
            600
        } else if remaining > 2_000 {
            400
        } else {
            250
        }
    }

    pub fn from_account_config<C: ProviderConfig + ?Sized>(
        config: &C,
        fallback_username: &str,
    ) -> Result<Self, String> {
        let (config_json, pin_owner) = (config.json(), config.pin_owner());
        let nested = serde_json::from_str::<NestedImapConfig>(config_json).ok();
        let flat = nested
            .as_ref()
            .and_then(|value| value.imap.clone())
            .or_else(|| serde_json::from_str::<FlatImapConfig>(config_json).ok())
            .ok_or_else(|| "invalid imap config JSON".to_string())?;

        let username = flat
            .username
            .unwrap_or_else(|| fallback_username.to_string());

        let password = flat.password.or_else(|| {
            crate::utils::environment::debug_env("SATCHEL_IMAP_PASSWORD")
                .or_else(|| crate::utils::environment::debug_env("SATCHEL_IMAP_TEST_PASSWORD"))
        });

        let password = password.ok_or_else(|| {
            "missing IMAP password in account config and SATCHEL_IMAP_PASSWORD env".to_string()
        })?;

        let nested_smtp = nested.and_then(|value| value.smtp);
        let inline_smtp = flat.smtp.clone();
        super::security::reject_contradiction("imap", flat.tls, flat.security)?;
        let nested_sent_copy = nested_smtp
            .as_ref()
            .and_then(|value| value.sent_copy)
            .or_else(|| inline_smtp.as_ref().and_then(|value| value.sent_copy))
            .unwrap_or_default();
        let smtp_tls = nested_smtp
            .as_ref()
            .and_then(|value| value.tls)
            .or_else(|| inline_smtp.as_ref().and_then(|value| value.tls))
            .or(flat.smtp_tls)
            .unwrap_or(true);
        let smtp_security = nested_smtp
            .as_ref()
            .and_then(|value| value.security)
            .or_else(|| inline_smtp.as_ref().and_then(|value| value.security))
            .or(flat.smtp_security);
        super::security::reject_contradiction("smtp", Some(smtp_tls), smtp_security)?;
        let smtp_test_server = super::security::plaintext_test_server(
            nested_smtp
                .as_ref()
                .or(inline_smtp.as_ref())
                .and_then(|value| value.plaintext_test_server),
        );
        let smtp_host = nested_smtp
            .as_ref()
            .and_then(|value| value.host.as_ref())
            .or_else(|| inline_smtp.as_ref().and_then(|value| value.host.as_ref()))
            .or(flat.smtp_host.as_ref())
            .cloned()
            .unwrap_or_else(|| flat.host.clone());
        let smtp_port = nested_smtp
            .as_ref()
            .and_then(|value| value.port)
            .or_else(|| inline_smtp.as_ref().and_then(|value| value.port))
            .or(flat.smtp_port)
            .unwrap_or(match smtp_security {
                Some(MailSecurity::Implicit) => 465,
                _ if smtp_tls => 587,
                _ => 25,
            });
        let smtp_username = nested_smtp
            .as_ref()
            .and_then(|value| value.username.as_ref())
            .or_else(|| {
                inline_smtp
                    .as_ref()
                    .and_then(|value| value.username.as_ref())
            })
            .or(flat.smtp_username.as_ref())
            .cloned()
            .unwrap_or_else(|| username.clone());
        let smtp_password = nested_smtp
            .as_ref()
            .and_then(|value| value.password.as_ref())
            .or_else(|| {
                inline_smtp
                    .as_ref()
                    .and_then(|value| value.password.as_ref())
            })
            .or(flat.smtp_password.as_ref())
            .cloned()
            .or_else(|| crate::utils::environment::debug_env("SATCHEL_SMTP_PASSWORD"))
            .unwrap_or_else(|| password.clone());
        let smtp_from_address = nested_smtp
            .as_ref()
            .and_then(|value| value.from_address.as_ref().or(value.from.as_ref()))
            .or_else(|| {
                inline_smtp
                    .as_ref()
                    .and_then(|value| value.from_address.as_ref().or(value.from.as_ref()))
            })
            .or(flat.smtp_from_address.as_ref().or(flat.smtp_from.as_ref()))
            .cloned()
            .unwrap_or_else(|| fallback_username.to_string());

        let imap_port = flat.port.unwrap_or(993);
        Ok(Self {
            config: Some(ImapRuntimeConfig {
                host: flat.host,
                port: imap_port,
                tls: flat.tls.unwrap_or(true),
                security: flat
                    .security
                    .unwrap_or_else(|| MailSecurity::imap_default(imap_port)),
                username,
                password,
                smtp: SmtpRuntimeConfig {
                    host: smtp_host,
                    port: smtp_port,
                    tls: smtp_tls,
                    security: smtp_security
                        .unwrap_or_else(|| MailSecurity::smtp_default(smtp_port)),
                    username: smtp_username,
                    password: smtp_password,
                    from_address: smtp_from_address,
                    pin_owner: pin_owner.clone(),
                    plaintext_test_server: smtp_test_server,
                },
                sent_copy: nested_sent_copy,
                pin_owner,
            }),
            body_window_days: configured_body_window_days(config_json),
            rejection: Default::default(),
            idle_gauge: None,
        })
    }

    /// Report this provider's IDLE connections to `gauge`.
    pub fn track_idle(&mut self, gauge: IdleGauge) {
        self.idle_gauge = Some(gauge);
    }

    pub async fn test_smtp_connection(&self) -> Result<(), String> {
        let smtp = &self
            .config
            .as_ref()
            .ok_or_else(|| "IMAP provider config missing".to_string())?
            .smtp;
        super::smtp::test_connection(smtp, Self::op_timeout()).await
    }

    /// The folder's state snapshot. With a matching `baseline` and CONDSTORE,
    /// flags are read only for what changed since; presence is always whole.
    async fn state_snapshot(
        &self,
        folder: &str,
        baseline: Option<FlagBaseline>,
        owed: &[u32],
    ) -> crate::sync::errors::SyncResult<Option<FlagSnapshot>> {
        // Markers are not written to Gmail's IMAP (`set_workflow_marker`);
        // the snapshot says so, and the account shows as local-only.
        let gmail_free = !self
            .config
            .as_ref()
            .is_some_and(|config| is_gmail_imap_host(&config.host));
        let mut session = self.login_session().await?;
        let capabilities = timeout(Self::op_timeout(), session.capabilities())
            .await
            .map_err(|_| "imap CAPABILITY timed out".to_string())?
            .map_err(|err| format!("imap CAPABILITY failed: {err}"))?;
        // RFC 7162 3.2.3: a server with QRESYNC supports CONDSTORE, whether or
        // not it advertises the word.
        let qresync = capabilities.has_str("QRESYNC");
        let condstore = tracks_modseq(capabilities.has_str("CONDSTORE"), qresync);
        if let Some(known) = baseline.filter(|_| qresync) {
            match select_qresync(&mut session, folder, known, Self::op_timeout()).await {
                Ok(Some(mut read)) => {
                    let wanted: Vec<u32> = owed
                        .iter()
                        .copied()
                        .filter(|uid| {
                            !read.changed.contains_key(uid)
                                && !read.vanished.iter().any(|range| range.contains(uid))
                        })
                        .collect();
                    // A refused write moved no modseq: read its UIDs directly.
                    match fetch_flags_of(&mut session, &wanted, Self::op_timeout()).await {
                        Ok(extra) => read.changed.extend(extra),
                        Err(error) => return Err(error.into()),
                    }
                    let _ = timeout(Self::op_timeout(), session.logout()).await;
                    return Ok(Some(qresync_snapshot(read, gmail_free, known)));
                }
                // Another generation, or a server that mishandles QRESYNC:
                // read the folder in full on a clean session.
                Ok(None) | Err(_) => {
                    drop(session);
                    session = self.login_session().await?;
                }
            }
        }
        let select = if condstore {
            timeout(Self::op_timeout(), session.select_condstore(folder)).await
        } else {
            timeout(Self::op_timeout(), session.select(folder)).await
        };
        let mut mailbox = select
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
        // Zero is NOMODSEQ: the mailbox cannot track changes.
        let highest_modseq = mailbox
            .highest_modseq
            .filter(|value| *value > 0 && condstore);

        // Same protocol requirement as `sync_messages`: without the generation
        // the snapshot cannot say which mailbox its UIDs belong to, and the
        // reconciler would either delete the wrong rows or skip the run.
        let remote_uidvalidity = mailbox
            .uid_validity
            .filter(|value| *value != 0)
            .ok_or_else(|| {
                format!("imap protocol violation: SELECT {folder} reported no UIDVALIDITY")
            })?;

        // A modseq below the baseline means the counter was reset.
        let delta = baseline
            .filter(|known| known.uidvalidity == remote_uidvalidity)
            .zip(highest_modseq)
            .filter(|(known, highest)| known.modseq <= *highest)
            .map(|(known, highest)| (known.modseq, highest));
        let incremental = delta.is_some();
        let mut fell_back = false;
        let states = match read_state_snapshot_since(
            &mut session,
            Self::op_timeout(),
            mailbox.exists,
            delta,
            owed,
        )
        .await?
        {
            Some(states) => states,
            None => {
                fell_back = true;
                drop(session);
                session = self.login_session().await?;
                mailbox = timeout(Self::op_timeout(), session.select(folder))
                    .await
                    .map_err(|_| format!("imap SELECT {folder} timed out"))?
                    .map_err(|error| format!("imap SELECT {folder} failed: {error}"))?;
                if mailbox.uid_validity != Some(remote_uidvalidity) {
                    return Err(
                        format!("imap UIDVALIDITY changed during the {folder} snapshot").into(),
                    );
                }
                read_sequence_state_snapshot(
                    &mut session,
                    Self::op_timeout(),
                    mailbox.exists,
                    remote_uidvalidity,
                )
                .await?
            }
        };

        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(Some(FlagSnapshot {
            snapshot: crate::providers::traits::RemoteMessageStateSnapshot {
                states,
                remote_uidvalidity: Some(remote_uidvalidity),
                custom_keywords: Some(keyword_support(gmail_free, &mailbox.permanent_flags)),
            },
            highest_modseq,
            // The sequence fallback after an ESEARCH reply reads every flag.
            incremental: incremental && !fell_back,
            vanished: None,
        }))
    }

    async fn login_session(&self) -> Result<async_imap::Session<TlsStream<TcpStream>>, String> {
        // One rejected login per run: the remaining folders and retries do
        // not repeat it.
        if let Some(message) = self.rejection.get() {
            return Err(message);
        }
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| "IMAP provider config missing".to_string())?;

        if !cfg.tls {
            return Err(super::security::PLAINTEXT_REFUSED_KEY.into());
        }

        let tcp_stream = timeout(
            Self::op_timeout(),
            TcpStream::connect((cfg.host.as_str(), cfg.port)),
        )
        .await
        .map_err(|_| "imap tcp connect timed out".to_string())?
        .map_err(|err| format!("imap tcp connect failed: {err}"))?;
        let peer = tcp_stream.peer_addr().ok().map(|address| address.ip());
        let target = TlsTarget {
            protocol: MailProtocol::Imap,
            port: cfg.port,
            login: cfg.username.clone(),
            owner: cfg.pin_owner.clone(),
        };
        let endpoint = Endpoint::new(target.owner.clone(), target.protocol, &cfg.host, cfg.port);

        crate::utils::network::enable_mail_keepalive(&tcp_stream)
            .map_err(|error| format!("imap keepalive setup failed: {error}"))?;
        let tls = TlsConnector::from(Arc::new(mail_tls_client_config(&target, peer)?));
        let server_name = rustls_pki_types::ServerName::try_from(cfg.host.clone())
            .map_err(|err| format!("invalid IMAP TLS server name: {err}"))?;
        let client = if cfg.security == MailSecurity::Starttls {
            let mut plain_client = async_imap::Client::new(tcp_stream);
            let _ = timeout(Self::op_timeout(), plain_client.read_response())
                .await
                .map_err(|_| "imap greeting read timed out".to_string())?
                .map_err(|err| format!("imap greeting read failed: {err}"))?;
            timeout(
                Self::op_timeout(),
                plain_client.run_command_and_check_ok("STARTTLS", None),
            )
            .await
            .map_err(|_| "imap STARTTLS timed out".to_string())?
            .map_err(|err| format!("imap STARTTLS failed: {err}"))?;
            let tls_stream = timeout(
                Self::op_timeout(),
                tls.connect(server_name.clone(), plain_client.into_inner()),
            )
            .await
            .map_err(|_| "imap tls handshake timed out".to_string())?
            .map_err(|err| super::tls_trust::handshake_error(&endpoint, &err))?;
            async_imap::Client::new(tls_stream)
        } else {
            let tls_stream = timeout(Self::op_timeout(), tls.connect(server_name, tcp_stream))
                .await
                .map_err(|_| "imap tls handshake timed out".to_string())?
                .map_err(|err| super::tls_trust::handshake_error(&endpoint, &err))?;
            let mut client = async_imap::Client::new(tls_stream);
            let _ = timeout(Self::op_timeout(), client.read_response())
                .await
                .map_err(|_| "imap greeting read timed out".to_string())?
                .map_err(|err| format!("imap greeting read failed: {err}"))?;
            client
        };

        let session = timeout(
            Self::op_timeout(),
            client.login(cfg.username.as_str(), cfg.password.as_str()),
        )
        .await
        .map_err(|_| "imap login timed out".to_string())?
        .map_err(|(err, _)| self.login_failed(&err))?;

        Ok(session)
    }

    /// The text of a failed login; a credential rejection is also recorded, so
    /// the rest of the run does not log in again.
    fn login_failed(&self, err: &async_imap::error::Error) -> String {
        let text = login_error_text(err);
        if login_rejects_credentials(err) {
            self.rejection.record(&text);
        }
        text
    }

    fn encode_cursor(state: ImapCursorState) -> String {
        serde_json::to_string(&state).expect("IMAP cursor has only JSON scalars")
    }

    fn parse_checkpoint(since: &SyncCheckpoint) -> (ParsedCursorState, Option<u32>) {
        let raw = since.cursor.as_deref();
        let inbound = raw.and_then(|value| serde_json::from_str::<ImapCheckpoint>(value).ok());
        let cursor = match &inbound {
            Some(inbound) => inbound.cursor.as_deref(),
            None => raw,
        };
        let parsed = cursor::parse_state(cursor, |raw| {
            let mut state = ImapCursorState::default();
            if let Some(value) = raw
                .strip_prefix("uid:")
                .and_then(|value| value.parse::<u32>().ok())
            {
                state.high_uid = value;
            } else if let Some(value) = raw
                .strip_prefix("seq:")
                .and_then(|value| value.parse::<u32>().ok())
            {
                state.high_seq = value;
            }
            state
        });
        (parsed, inbound.map(|value| value.db_uidvalidity.get()))
    }

    fn message_refs_by_folder(
        messages: &[MessageRef],
    ) -> SyncResult<std::collections::HashMap<String, UidMutationGroup>> {
        let mut grouped = std::collections::HashMap::<String, UidMutationGroup>::new();
        for message in messages {
            let folder = message
                .source_folder
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| permanent_imap_error("backend.errors.imapMutationInvalidRef", ""))?;
            let uid = message
                .remote_id
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    permanent_imap_error("backend.errors.imapMutationInvalidRef", folder)
                })?;
            let expected_uidvalidity = message
                .source_uidvalidity
                .filter(|value| *value != 0)
                .ok_or_else(|| {
                    permanent_imap_error("backend.errors.imapUidValidityMissing", folder)
                })?;

            let entry = grouped
                .entry(folder.to_string())
                .or_insert_with(|| UidMutationGroup {
                    expected_uidvalidity,
                    uids: Vec::new(),
                });
            if entry.expected_uidvalidity != expected_uidvalidity {
                return Err(permanent_imap_error(
                    "backend.errors.imapMixedUidValidity",
                    folder,
                ));
            }
            entry.uids.push(uid);
        }
        for group in grouped.values_mut() {
            group.uids.sort_unstable();
            group.uids.dedup();
        }
        Ok(grouped)
    }

    fn uid_set(uids: &[u32]) -> String {
        uids.iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Sorted, deduplicated UIDs in groups small enough for one command line
    /// (Dovecot rejects lines over 64 KB). Mutations run once per group.
    fn uid_chunks(uids: &[u32]) -> Vec<Vec<u32>> {
        let mut sorted = uids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        sorted
            .chunks(MAX_UIDS_PER_COMMAND)
            .map(<[u32]>::to_vec)
            .collect()
    }

    /// Like `uid_set`, with runs of consecutive UIDs written as `a:b`.
    /// Expects sorted, unique input, as `uid_chunks` returns it.
    fn uid_ranges(uids: &[u32]) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut iter = uids.iter().copied().peekable();
        while let Some(first) = iter.next() {
            let mut last = first;
            while iter
                .next_if(|next| last.checked_add(1) == Some(*next))
                .is_some()
            {
                last += 1;
            }
            parts.push(if first == last {
                first.to_string()
            } else {
                format!("{first}:{last}")
            });
        }
        parts.join(",")
    }

    /// A `NO` or `BAD` on a flag STORE is the server's answer (read-only or
    /// ACL-restricted folder): retrying cannot change it, and a transient row
    /// would hold every later row of the account. Server-side outages that
    /// announce themselves with a response code stay retryable.
    async fn apply_uid_store<T>(
        session: &mut async_imap::Session<T>,
        uid_set: &str,
        query: &str,
    ) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        match timeout(
            Self::op_timeout(),
            session.run_command_and_check_ok(format!("UID STORE {uid_set} {query}")),
        )
        .await
        {
            Err(_) => Err("imap UID STORE timed out".into()),
            Ok(Ok(())) => Ok(()),
            Ok(Err(
                async_imap::error::Error::No(reason) | async_imap::error::Error::Bad(reason),
            )) if refusal_is_temporary(&reason) => Err(SyncError::Transient(format!(
                "imap UID STORE failed: {reason}"
            ))),
            Ok(Err(
                error @ (async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_)),
            )) => {
                tracing::warn!(%error, "IMAP flag STORE refused");
                Err(SyncError::Permanent(
                    "backend.errors.imapFlagStoreRefused".into(),
                ))
            }
            Ok(Err(error)) => Err(format!("imap UID STORE failed: {error}").into()),
        }
    }

    /// SELECT before a mutation. A refusal that says the account may not open
    /// the folder will not change on retry; anything else stays retryable.
    async fn select_for_mutation<T>(
        session: &mut async_imap::Session<T>,
        folder: &str,
    ) -> SyncResult<async_imap::types::Mailbox>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        match timeout(Self::op_timeout(), session.select(folder)).await {
            Err(_) => Err(format!("imap SELECT {folder} timed out").into()),
            Ok(Ok(mailbox)) => Ok(mailbox),
            Ok(Err(
                error @ (async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_)),
            )) if matches!(
                folder_refusal_code(&error).as_deref(),
                Some("NOPERM" | "NONEXISTENT" | "AUTHORIZATIONFAILED")
            ) =>
            {
                tracing::warn!(%folder, %error, "IMAP SELECT refused");
                Err(SyncError::Permanent(
                    "backend.errors.imapFolderAccessRefused".into(),
                ))
            }
            Ok(Err(error)) => Err(format!("imap SELECT {folder} failed: {error}").into()),
        }
    }

    /// Only these UIDs can be removed, including when another session has
    /// marked unrelated messages in the same mailbox as deleted.
    async fn delete_uids<T>(session: &mut async_imap::Session<T>, uids: &[u32]) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        for chunk in Self::uid_chunks(uids) {
            let uid_set = Self::uid_ranges(&chunk);
            for command in [
                format!("UID STORE {uid_set} +FLAGS.SILENT (\\Deleted)"),
                format!("UID EXPUNGE {uid_set}"),
            ] {
                match timeout(
                    Self::op_timeout(),
                    session.run_command_and_check_ok(&command),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) if is_server_rejection(&error) => {
                        tracing::warn!(%command, %error, "IMAP selective deletion refused");
                        return Err(SyncError::Permanent(
                            "backend.errors.imapDeleteRefused".into(),
                        ));
                    }
                    Ok(Err(error)) => return Err(format!("imap {command} failed: {error}").into()),
                    Err(_) => return Err(format!("imap {command} timed out").into()),
                }
            }
        }
        Ok(())
    }

    async fn uid_expunge_supported<T>(session: &mut async_imap::Session<T>) -> Result<bool, String>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mut supported = None;
        timeout(
            Self::op_timeout(),
            read_checked_command(session, "CAPABILITY", |response| {
                if let Response::Capabilities(capabilities) = response {
                    supported = Some(capabilities.iter().any(|capability| {
                        matches!(capability, Capability::Atom(name)
                            if name.eq_ignore_ascii_case("UIDPLUS") || name.eq_ignore_ascii_case("IMAP4rev2"))
                    }));
                }
            }),
        )
        .await
        .map_err(|_| "imap CAPABILITY timed out".to_string())?
        .map_err(|err| format!("imap CAPABILITY failed: {err}"))?;
        supported.ok_or_else(|| "imap CAPABILITY returned no capabilities".to_string())
    }

    fn require_uid_expunge(supported: bool) -> SyncResult<()> {
        if supported {
            return Ok(());
        }
        Err(SyncError::Permanent(IMAP_UID_EXPUNGE_UNSUPPORTED.into()))
    }

    async fn append_replacement_draft<T>(
        session: &mut async_imap::Session<T>,
        folder: &str,
        raw: &[u8],
        message_id: &str,
        previous_identifier: Option<&str>,
    ) -> SyncResult<UploadedDraft>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        if !Self::uid_expunge_supported(session).await? {
            return Err(SyncError::Permanent(
                "backend.errors.imapDraftSyncUnsupported".into(),
            ));
        }
        // A numeric legacy reference has no UIDVALIDITY and cannot identify
        // the old draft. Leave the editable revision on this device.
        if previous_identifier.is_some_and(is_numeric_imap_uid) {
            return Err(permanent_imap_error(
                "backend.errors.imapDraftUidWithoutValidity",
                folder,
            ));
        }
        let previous = previous_identifier.filter(|id| *id != message_id);
        let mut old_uids = std::collections::BTreeSet::new();
        for identifier in std::iter::once(message_id).chain(previous) {
            old_uids.extend(Self::find_draft_uids(session, identifier).await?);
        }
        let needs_review =
            || SyncError::Permanent("backend.errors.imapDraftSyncNeedsReview".into());
        // A previous APPEND may have succeeded while cleanup failed. Stop
        // before another APPEND, even when a new edit superseded its queue row.
        if old_uids.len() > 1 {
            return Err(needs_review());
        }

        let append_timeout = crate::utils::http::upload_timeout(Self::op_timeout(), raw.len());
        let appended = match timeout(
            append_timeout,
            append_with_uid(session, folder, "(\\Draft)", raw),
        )
        .await
        {
            Ok(Ok(appended)) => appended,
            Ok(Err(error))
                if is_server_rejection(&error)
                    || matches!(error, async_imap::error::Error::Validate(_)) =>
            {
                return Err(format!("imap APPEND {folder} failed: {error}").into());
            }
            result => {
                tracing::warn!(?result, %folder, "IMAP draft APPEND outcome unknown");
                return Err(needs_review());
            }
        };

        if let Some(uid) = old_uids.first() {
            if let Err(error) = Self::delete_uids(session, &[*uid]).await {
                tracing::warn!(%error, "IMAP draft appended but its previous revision could not be removed");
                return Err(needs_review());
            }
        }

        Ok(UploadedDraft {
            id: encode_imap_draft_ref(folder, message_id),
            version: appended.map(|(validity, uid)| format!("{validity}:{uid}")),
        })
    }

    /// Remove exactly the revision `uid` of `validity`, in the session that
    /// checked the generation. Another generation keeps whatever holds it.
    async fn delete_draft_revision<T>(
        session: &mut async_imap::Session<T>,
        folder: &str,
        validity: u32,
        uid: u32,
    ) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mailbox = Self::select_for_mutation(session, folder).await?;
        if mailbox.uid_validity != Some(validity) {
            return Ok(());
        }
        Self::require_uid_expunge(Self::uid_expunge_supported(session).await?)?;
        Self::delete_uids(session, &[uid]).await
    }

    async fn move_messages_on_session<T>(
        session: &mut async_imap::Session<T>,
        grouped: std::collections::HashMap<String, UidMutationGroup>,
        target: &str,
    ) -> SyncResult<MoveReceipt>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mut uid_expunge = None;
        let mut receipt = crate::providers::traits::MoveReceipt::default();
        for (folder, group) in grouped {
            let mailbox = Self::select_for_mutation(session, &folder).await?;
            group.validate_generation(&folder, mailbox.uid_validity)?;

            for chunk in Self::uid_chunks(&group.uids) {
                let uid_set = Self::uid_ranges(&chunk);
                let command = format!("UID MOVE {uid_set} {}", quoted_mailbox(target));
                let move_result = timeout(
                    Self::op_timeout(),
                    read_checked_command(
                        session,
                        &command,
                        collect_copyuid(&folder, chunk.len(), &mut receipt),
                    ),
                )
                .await
                .map_err(|_| "imap UID MOVE timed out".to_string())?;

                if let Err(error) = move_result {
                    // Only a declined MOVE is a case for COPY. A broken exchange
                    // may have moved part of the set already, and copying on top
                    // of that duplicates mail in the target.
                    if !is_server_rejection(&error) {
                        return Err(format!("imap UID MOVE failed: {error}").into());
                    }
                    Self::copy_and_remove_source(
                        session,
                        &folder,
                        &chunk,
                        target,
                        &mut uid_expunge,
                        &mut receipt,
                    )
                    .await?;
                }
            }
        }

        Ok(receipt)
    }

    async fn delete_messages_on_session<T>(
        session: &mut async_imap::Session<T>,
        grouped: std::collections::HashMap<String, UidMutationGroup>,
    ) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        Self::require_uid_expunge(Self::uid_expunge_supported(session).await?)?;
        for (folder, group) in grouped {
            let mailbox = Self::select_for_mutation(session, &folder).await?;
            group.validate_generation(&folder, mailbox.uid_validity)?;
            Self::delete_uids(session, &group.uids).await?;
        }

        Ok(())
    }

    async fn find_draft_uids<T>(
        session: &mut async_imap::Session<T>,
        identifier: &str,
    ) -> SyncResult<std::collections::HashSet<u32>>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        if identifier.is_empty() || identifier.contains(['\r', '\n', '\0']) {
            return Err(SyncError::Permanent(
                "backend.errors.imapMutationInvalidRef".into(),
            ));
        }
        let escaped = identifier.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(checked_uid_search(
            session,
            &format!(r#"HEADER Message-ID "{escaped}""#),
            Self::op_timeout(),
            "draft search",
        )
        .await?)
    }

    async fn delete_selected_draft<T>(
        session: &mut async_imap::Session<T>,
        identifier: &str,
    ) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let mut uids = Self::find_draft_uids(session, identifier)
            .await?
            .into_iter()
            .collect::<Vec<_>>();
        if uids.is_empty() {
            return Ok(());
        }
        Self::require_uid_expunge(Self::uid_expunge_supported(session).await?)?;
        uids.sort_unstable();
        Self::delete_uids(session, &uids).await
    }

    /// Once COPY might have happened, replaying the entire operation would
    /// copy the same source UID again. Leave both folders for the user to
    /// inspect if the verdict or source cleanup is unknown.
    async fn copy_and_remove_source<T>(
        session: &mut async_imap::Session<T>,
        folder: &str,
        uids: &[u32],
        target: &str,
        uid_expunge: &mut Option<bool>,
        receipt: &mut MoveReceipt,
    ) -> SyncResult<()>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        // Settle capability before COPY. If cleanup is unsupported, the
        // queue must stop here without leaving a copy behind on each retry.
        let supported = match *uid_expunge {
            Some(supported) => supported,
            None => *uid_expunge.insert(Self::uid_expunge_supported(session).await?),
        };
        Self::require_uid_expunge(supported)?;
        let needs_review = |error: String| {
            tracing::warn!(%error, "IMAP COPY move stopped after possible destination copy");
            SyncError::Permanent(IMAP_MOVE_COPY_NEEDS_REVIEW.into())
        };
        let uid_set = Self::uid_ranges(uids);
        let command = format!("UID COPY {uid_set} {}", quoted_mailbox(target));
        match timeout(
            Self::op_timeout(),
            read_checked_command(
                session,
                &command,
                collect_copyuid(folder, uids.len(), receipt),
            ),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error))
                if is_server_rejection(&error)
                    || matches!(error, async_imap::error::Error::Validate(_)) =>
            {
                tracing::warn!(%error, "IMAP COPY was refused");
                return Err(SyncError::Permanent(IMAP_MOVE_COPY_REFUSED.into()));
            }
            Ok(Err(error)) => return Err(needs_review(format!("imap UID COPY failed: {error}"))),
            Err(_) => return Err(needs_review("imap UID COPY timed out".into())),
        }
        Self::delete_uids(session, uids)
            .await
            .map_err(|error| needs_review(error.to_string()))
    }
}

/// Whether the server declined a command it understood.
///
/// Only a `NO`/`BAD` answer leaves the session in a known state and says
/// something about the command. Every other error is the exchange itself
/// breaking, and a fallback would run blind on a connection whose state is
/// unknown.
fn is_server_rejection(error: &async_imap::error::Error) -> bool {
    matches!(
        error,
        async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_)
    )
}

/// What the incremental fetch asks for, per message.
const MESSAGE_FETCH_ITEMS: &str =
    "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER] BODY.PEEK[TEXT])";

/// What the listing ahead of it asks for: enough to plan, nothing to parse.
const MESSAGE_LISTING_ITEMS: &str = "(UID RFC822.SIZE)";

/// One new message as the listing reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListedMessage {
    uid: u32,
    seq: u32,
    size: u64,
}

/// How much one command and one run may download.
///
/// A chunk is one `UID FETCH` and has to finish inside its own deadline; the
/// run is what one `sync_messages` call holds in memory and what the account
/// lock waits for. A message above the chunk budget still goes, alone.
#[derive(Debug, Clone, Copy)]
struct FetchLimits {
    chunk_messages: usize,
    chunk_bytes: u64,
    run_messages: usize,
    run_bytes: u64,
}

const FETCH_LIMITS: FetchLimits = FetchLimits {
    chunk_messages: 50,
    chunk_bytes: 4 * 1024 * 1024,
    run_messages: 500,
    run_bytes: 48 * 1024 * 1024,
};

/// The slowest link a chunk deadline still accepts, in bytes per second.
///
/// One deadline for a whole response failed every mail above roughly what the
/// line moves in 20 seconds — and failed it again on every retry, because the
/// cursor never got past it. The deadline grows with what the chunk carries.
const MIN_FETCH_THROUGHPUT: u64 = 64 * 1024;

/// The chunks one run fetches, and how many listed messages wait for the next.
#[derive(Debug, Default, PartialEq, Eq)]
struct FetchPlan {
    chunks: Vec<Vec<ListedMessage>>,
    deferred: usize,
}

/// Keep the listing's new messages, ascending by UID.
///
/// `n:*` always names the highest message, even when `n` is past it (RFC 3501
/// §6.4.8), so the cursor filter still applies. Entries without a UID are a
/// protocol violation and only counted.
fn listed_messages(
    entries: impl IntoIterator<Item = (Option<u32>, u32, Option<u32>)>,
    since_uid: u32,
    since_seq: u32,
) -> (Vec<ListedMessage>, usize) {
    let mut uidless = 0usize;
    let mut listed = Vec::new();
    for (uid, seq, size) in entries {
        let Some(uid) = uid.filter(|uid| *uid > 0) else {
            uidless += 1;
            continue;
        };
        let new = if since_uid > 0 {
            uid > since_uid
        } else if since_seq > 0 {
            seq > since_seq
        } else {
            true
        };
        if new {
            listed.push(ListedMessage {
                uid,
                seq,
                size: u64::from(size.unwrap_or(0)),
            });
        }
    }
    listed.sort_by_key(|message| message.uid);
    listed.dedup_by_key(|message| message.uid);
    (listed, uidless)
}

/// Cut the listed messages into chunks in cursor order until the run is full.
/// Incremental sync walks forward by UID and backfill walks backward by
/// sequence. The first message is always taken, however large.
fn plan_fetch(listed: &[ListedMessage], limits: FetchLimits) -> FetchPlan {
    let mut plan = FetchPlan::default();
    let mut current = Vec::new();
    let mut current_bytes = 0u64;
    let mut run_bytes = 0u64;
    // `index` is also the number of messages the run has taken so far.
    for (index, message) in listed.iter().enumerate() {
        let run_full = index > 0
            && (index >= limits.run_messages
                || run_bytes.saturating_add(message.size) > limits.run_bytes);
        if run_full {
            plan.deferred = listed.len() - index;
            break;
        }
        let chunk_full = !current.is_empty()
            && (current.len() >= limits.chunk_messages
                || current_bytes.saturating_add(message.size) > limits.chunk_bytes);
        if chunk_full {
            plan.chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current.push(*message);
        current_bytes = current_bytes.saturating_add(message.size);
        run_bytes = run_bytes.saturating_add(message.size);
    }
    if !current.is_empty() {
        plan.chunks.push(current);
    }
    plan
}

/// The deadline for one chunk: the usual one, plus the time its bytes need on
/// a slow line.
fn chunk_timeout(base: Duration, chunk: &[ListedMessage]) -> Duration {
    let bytes: u64 = chunk.iter().map(|message| message.size).sum();
    base + Duration::from_secs(bytes / MIN_FETCH_THROUGHPUT)
}

/// Where the cursor stands once the first `completed` chunks have arrived.
///
/// Returns `(high_uid, high_seq, pending)`. Everything at or below `high_uid`
/// has been fetched — a message the server expunged between listing and
/// fetching is gone for good and needs no second look. `pending` is what the
/// next run still has to fetch.
fn advance_after_chunks(
    since_uid: u32,
    since_seq: u32,
    plan: &FetchPlan,
    completed: usize,
) -> (u32, u32, u32) {
    let done = &plan.chunks[..completed.min(plan.chunks.len())];
    let high_uid = done
        .iter()
        .flatten()
        .map(|message| message.uid)
        .fold(since_uid, u32::max);
    let high_seq = done
        .iter()
        .flatten()
        .map(|message| message.seq)
        .fold(since_seq, u32::max);
    let pending = plan.chunks[done.len()..]
        .iter()
        .map(Vec::len)
        .sum::<usize>()
        + plan.deferred;
    (
        high_uid,
        high_seq,
        u32::try_from(pending).unwrap_or(u32::MAX),
    )
}

/// What the chunked fetch brought back.
#[derive(Debug, Default)]
struct ChunkedFetch {
    entries: Vec<SyncFetch>,
    /// Chunks that arrived in full, counted from the first.
    completed: usize,
    /// Why the run stopped early. The session is then in an unknown state.
    interrupted: Option<String>,
}

/// Fetch the planned chunks one `UID FETCH` at a time.
///
/// A chunk that breaks off ends the run but keeps what came before it: the
/// caller commits those messages and moves the cursor to their end, so the
/// next run picks up at the broken chunk instead of downloading everything
/// again. Only a failure of the very first chunk is an error.
async fn fetch_planned_chunks<T>(
    session: &mut async_imap::Session<T>,
    plan: &FetchPlan,
    base_timeout: Duration,
) -> Result<ChunkedFetch, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut fetched = ChunkedFetch::default();
    for chunk in &plan.chunks {
        let wanted: std::collections::HashSet<u32> =
            chunk.iter().map(|message| message.uid).collect();
        let uid_set = chunk
            .iter()
            .map(|message| message.uid.to_string())
            .collect::<Vec<_>>()
            .join(",");
        match collect_sync_fetch(
            session,
            chunk_timeout(base_timeout, chunk),
            &format!("UID FETCH {uid_set} {MESSAGE_FETCH_ITEMS}"),
            "UID FETCH",
        )
        .await
        {
            Ok(entries) => {
                // An unsolicited FETCH for another message (a flag change)
                // carries no body and must not land as an empty message. One
                // without a UID cannot be matched to the request at all.
                fetched.entries.extend(
                    entries
                        .into_iter()
                        .filter(|entry| entry.uid.is_some_and(|uid| wanted.contains(&uid))),
                );
                fetched.completed += 1;
            }
            Err(error) if fetched.completed == 0 => return Err(error),
            Err(error) => {
                fetched.interrupted = Some(error);
                break;
            }
        }
    }
    Ok(fetched)
}

/// What every envelope of one fetch shares.
#[derive(Clone)]
struct EnvelopeContext {
    folder: String,
    uidvalidity: u32,
    source_id: SourceId,
    ingested_at: chrono::DateTime<chrono::Utc>,
    receiver: String,
}

/// Parse a batch of fetched messages into envelopes off the async runtime.
///
/// MIME parsing a backfill batch of a thousand messages, or one message with
/// a 25 MB attachment, is CPU work measured in seconds; on a runtime worker it
/// stalls every IPC call scheduled behind it. Returns the envelopes and
/// the number of entries discarded for lacking a UID.
async fn envelopes_off_runtime(
    entries: Vec<SyncFetch>,
    context: EnvelopeContext,
) -> Result<(Vec<MessageEnvelope>, usize), String> {
    if entries.is_empty() {
        return Ok((Vec::new(), 0));
    }
    tokio::task::spawn_blocking(move || {
        let mut uidless = 0usize;
        let mut envelopes = Vec::with_capacity(entries.len());
        for entry in &entries {
            // The FETCH asked for the UID. Answering without one is a protocol
            // violation, and the sequence number this used to fall back to
            // ends up in `messages.remote_id` — from where a later UID MOVE
            // or UID STORE addresses a different message entirely.
            let Some(uid) = entry.uid.filter(|uid| *uid > 0) else {
                uidless += 1;
                continue;
            };
            envelopes.push(envelope_from_fetch(entry, uid, &context));
        }
        (envelopes, uidless)
    })
    .await
    .map_err(|error| format!("imap message parsing failed: {error}"))
}

impl ImapProvider {
    /// LIST on a fresh session; with `read_quota`, the quota of INBOX is read
    /// on the same session before it logs out.
    async fn list_folders(
        &self,
        read_quota: bool,
    ) -> SyncResult<(Vec<RemoteFolder>, super::quota::QuotaProbe)> {
        let mut session = self.login_session().await?;
        let mut folders = checked_list(&mut session, r#"LIST "" "*""#, Self::op_timeout())
            .await?
            .into_iter()
            .map(|entry| entry.folder)
            .collect::<Vec<_>>();

        if folders.is_empty() {
            folders.push(RemoteFolder {
                id: "INBOX".into(),
                name: "INBOX".into(),
                kind: Some("inbox".into()),
            });
        }

        if !Self::sync_all_folders() {
            let aside = folders
                .iter()
                .find(|folder| crate::workflow::states::is_aside_folder(&folder.name))
                .cloned();
            if let Some(inbox) = folders
                .iter()
                .find(|folder| folder.name.eq_ignore_ascii_case("INBOX"))
                .cloned()
            {
                folders = vec![inbox];
                if let Some(aside) = aside {
                    folders.push(aside);
                }
            } else {
                folders = folders.into_iter().take(1).collect();
            }
        }

        let quota = if read_quota {
            super::quota::read_imap_quota(&mut session, Self::op_timeout()).await
        } else {
            super::quota::QuotaProbe::Unsupported
        };
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok((folders, quota))
    }

    async fn sync_mailbox<T>(
        &self,
        session: &mut async_imap::Session<T>,
        folder: &str,
        since: SyncCheckpoint,
    ) -> SyncResult<SyncBatch>
    where
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
    {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| "IMAP provider config missing".to_string())?;
        let core_source_id = SourceId::new(format!("imap/{}/{}", cfg.host, cfg.username));

        let mailbox = timeout(Self::op_timeout(), session.select(folder))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;

        let exists = mailbox.exists;
        let (parsed_cursor, db_uidvalidity) = Self::parse_checkpoint(&since);
        let mut cursor_state = parsed_cursor.state;
        // RFC 3501 requires UIDVALIDITY in the SELECT response. Reading a
        // missing one as 0 turned a generation change into a silent no-op:
        // the folder kept a UID anchor from a generation that no longer
        // exists and never saw another message.
        let server_uidvalidity = mailbox
            .uid_validity
            .filter(|value| *value != 0)
            .ok_or_else(|| {
                format!("imap protocol violation: SELECT {folder} reported no UIDVALIDITY")
            })?;
        let mut has_cursor = parsed_cursor.had_checkpoint;
        let decision =
            imap_generation_decision(cursor_state.uidvalidity, db_uidvalidity, server_uidvalidity);
        let reset_folder = decision == GenerationDecision::Reset;
        if reset_folder
            || (decision == GenerationDecision::WindowOnly && cursor_state.uidvalidity != 0)
        {
            cursor_state = ImapCursorState::default();
            has_cursor = false;
        }
        if exists == 0 {
            // A mailbox can become empty during recovery. Finish both passes
            // and record the observed generation even without a UID anchor.
            let previous_uid = if decision == GenerationDecision::Continue {
                cursor_state.high_uid
            } else {
                0
            };
            let cursor = Some(Self::encode_cursor(ImapCursorState {
                high_uid: previous_uid.max(mailbox.uid_next.unwrap_or(1).saturating_sub(1)),
                uidvalidity: server_uidvalidity,
                format_version: Self::CURSOR_FORMAT_VERSION,
                ..Default::default()
            }));
            let _ = timeout(Self::op_timeout(), session.logout()).await;
            return Ok(SyncBatch {
                flag_updates: Vec::new(),
                messages: vec![],
                removals: Vec::new(),
                remote_uidvalidity: Some(server_uidvalidity),
                reset_folder,
                snapshot_required: true,
                interruption: None,
                next: SyncCheckpoint { cursor },
            });
        }

        let fetch_window = std::env::var("SATCHEL_IMAP_FETCH_WINDOW")
            .ok()
            .and_then(|raw| raw.parse::<u32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(200);
        let initial_window = Self::initial_window();
        if cursor_state.backfill_next_seq > 0
            && cursor_state.backfill_total_seq < cursor_state.backfill_next_seq
        {
            cursor_state.backfill_total_seq = cursor_state.backfill_next_seq;
        }
        // Without a generation on either side the anchors could belong to a
        // mailbox that no longer exists. The window plus the backfill carry
        // this one run; the cursor records the generation for the next.
        let anchored = decision != GenerationDecision::WindowOnly;
        let since_uid = if anchored { cursor_state.high_uid } else { 0 };
        let since_seq = if anchored { cursor_state.high_seq } else { 0 };
        Self::prepare_envelope_repair(&mut cursor_state, has_cursor, exists);

        let incremental_window = if has_cursor {
            fetch_window
        } else {
            initial_window
        };
        let tail_start = if exists > incremental_window {
            exists - incremental_window + 1
        } else {
            1
        };

        // Incremental sync with a known UID cursor uses UID FETCH so that *every*
        // message newer than the cursor is fetched, no matter how many arrived since
        // the last run. A fixed seq-number tail window would silently skip mail once
        // more than `fetch_window` messages arrive between syncs (the cursor would
        // jump past them for good). Legacy seq-only cursors and fresh folders keep
        // the bounded window; older history flows in via the backfill below.
        //
        // The first FETCH lists only UIDs and sizes. The bodies follow in
        // bounded chunks, oldest first, and the cursor moves only as far as the
        // chunks that arrived: a run that fills its budget or loses a chunk
        // leaves the rest to the next run, instead of failing the folder and
        // starting the same download over on every retry.
        let verified_empty_cursor = has_cursor
            && cursor_state.uidvalidity == server_uidvalidity
            && cursor_state.high_seq == 0
            && cursor_state.backfill_next_seq == 0;
        let use_uid_fetch = has_cursor && (since_uid > 0 || verified_empty_cursor);
        let listing = if use_uid_fetch {
            let uid_set = format!("{}:*", since_uid.saturating_add(1));
            collect_sync_fetch(
                session,
                Self::op_timeout(),
                &format!("UID FETCH {uid_set} {MESSAGE_LISTING_ITEMS}"),
                "UID FETCH",
            )
            .await?
        } else {
            let seq_set = if has_cursor {
                let start_seq = if exists > fetch_window {
                    exists - fetch_window + 1
                } else {
                    1
                };
                format!("{start_seq}:*")
            } else {
                format!("{tail_start}:*")
            };
            collect_sync_fetch(
                session,
                Self::op_timeout(),
                &format!("FETCH {seq_set} {MESSAGE_LISTING_ITEMS}"),
                "FETCH",
            )
            .await?
        };
        let (listed, mut uidless_entries) = listed_messages(
            listing
                .iter()
                .map(|entry| (entry.uid, entry.message, entry.size)),
            since_uid,
            since_seq,
        );
        let plan = plan_fetch(&listed, FETCH_LIMITS);
        let fetched = fetch_planned_chunks(session, &plan, Self::op_timeout()).await?;
        let (high_uid, high_seq, incremental_pending) =
            advance_after_chunks(since_uid, since_seq, &plan, fetched.completed);
        // A broken-off chunk leaves the connection mid-response. The backfill
        // and the LOGOUT would only wait out their own deadlines on it.
        let mut session_usable = fetched.interrupted.is_none();
        if let Some(error) = fetched.interrupted.as_deref() {
            tracing::warn!(
                folder,
                %error,
                committed_chunks = fetched.completed,
                pending = incremental_pending,
                "imap incremental fetch broke off, keeping the chunks that arrived"
            );
        }

        let mut entries = fetched.entries;
        entries.sort_by_key(|entry| entry.uid.unwrap_or(entry.message));
        // One reference point for the whole batch: two messages of the same
        // run must not be clamped against two different clocks.
        let envelope_context = EnvelopeContext {
            folder: folder.to_string(),
            uidvalidity: server_uidvalidity,
            source_id: core_source_id.clone(),
            ingested_at: chrono::Utc::now(),
            receiver: cfg.host.clone(),
        };
        let (mut messages, uidless) =
            envelopes_off_runtime(entries, envelope_context.clone()).await?;
        uidless_entries += uidless;

        cursor_state.high_uid = high_uid;
        cursor_state.high_seq = high_seq;
        cursor_state.incremental_pending = incremental_pending;

        if let Some(resume) = backfill_resume_seq(
            since_uid,
            cursor_state.backfill_next_seq,
            if use_uid_fetch { 1 } else { tail_start },
        ) {
            cursor_state.backfill_next_seq = resume;
            cursor_state.backfill_total_seq = resume;
        }

        // A run whose incremental fetch broke off leaves the backfill where it
        // is; the next run continues both.
        if cursor_state.backfill_next_seq > 0 && session_usable {
            let backfill_end = cursor_state.backfill_next_seq.min(exists);
            if backfill_end > 0 {
                let backfill_window = Self::backfill_window(backfill_end);
                let backfill_start = if backfill_end > backfill_window {
                    backfill_end - backfill_window + 1
                } else {
                    1
                };
                let backfill = Self::fetch_backfill_page(
                    session,
                    backfill_start,
                    backfill_end,
                    self.body_cutoff(),
                    FETCH_LIMITS,
                )
                .await;
                let backfill = match backfill {
                    Ok((older, next)) => envelopes_off_runtime(older, envelope_context)
                        .await
                        .map(|(messages, uidless)| (messages, uidless, next)),
                    Err(error) => {
                        session_usable = false;
                        Err(error)
                    }
                };
                match backfill {
                    Ok((older, uidless, next)) => {
                        messages.extend(older);
                        uidless_entries += uidless;
                        cursor_state.backfill_next_seq = next;
                    }
                    Err(error) if fetched.completed == 0 => return Err(error.into()),
                    Err(error) => tracing::warn!(
                        folder, %error, backfill_start, backfill_end,
                        "imap backfill failed, keeping incremental progress"
                    ),
                }
            } else {
                cursor_state.backfill_next_seq = 0;
            }
        }

        cursor_state.format_version = Self::CURSOR_FORMAT_VERSION;
        cursor_state.uidvalidity = server_uidvalidity;

        let next_cursor = Self::encode_cursor(cursor_state);

        if uidless_entries > 0 {
            tracing::warn!(
                folder,
                discarded = uidless_entries,
                "imap protocol violation: FETCH answered with an invalid UID, entries discarded"
            );
        }

        if session_usable {
            let _ = timeout(Self::op_timeout(), session.logout()).await;
        }
        Ok(SyncBatch {
            flag_updates: Vec::new(),
            messages,
            removals: Vec::new(),
            remote_uidvalidity: Some(server_uidvalidity),
            reset_folder,
            snapshot_required: true,
            interruption: None,
            next: SyncCheckpoint {
                cursor: Some(next_cursor),
            },
        })
    }
}

#[async_trait::async_trait]
impl MailProvider for ImapProvider {
    fn credential_rejection(&self) -> Option<super::traits::CredentialRejection> {
        Some(self.rejection.clone())
    }

    async fn sync_folders(&self) -> crate::sync::errors::SyncResult<Vec<RemoteFolder>> {
        Ok(self.list_folders(false).await?.0)
    }

    async fn sync_folders_with_quota(
        &self,
    ) -> SyncResult<(Vec<RemoteFolder>, super::quota::QuotaProbe)> {
        self.list_folders(true).await
    }

    async fn sync_messages(
        &self,
        folder: &str,
        since: SyncCheckpoint,
    ) -> crate::sync::errors::SyncResult<SyncBatch> {
        let mut session = self.login_session().await?;
        self.sync_mailbox(&mut session, folder, since).await
    }

    async fn fetch_messages_by_remote_ids(
        &self,
        folder: &str,
        remote_ids: &[String],
    ) -> crate::sync::errors::SyncResult<Option<SyncBatch>> {
        let uids: Vec<u32> = remote_ids
            .iter()
            .filter_map(|id| id.parse::<u32>().ok().filter(|uid| *uid > 0))
            .collect();
        if uids.len() != remote_ids.len() {
            return Err(format!("imap UID FETCH in {folder}: not a UID in {remote_ids:?}").into());
        }
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| "IMAP provider config missing".to_string())?;
        let core_source_id = SourceId::new(format!("imap/{}/{}", cfg.host, cfg.username));
        let mut session = self.login_session().await?;
        let mailbox = timeout(Self::op_timeout(), session.select(folder))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
        let server_uidvalidity = mailbox
            .uid_validity
            .filter(|value| *value != 0)
            .ok_or_else(|| {
                format!("imap protocol violation: SELECT {folder} reported no UIDVALIDITY")
            })?;
        let mut messages = Vec::new();
        if !uids.is_empty() {
            let uid_set = uids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let fetched = collect_sync_fetch(
                &mut session,
                Self::op_timeout(),
                &format!("UID FETCH {uid_set} {MESSAGE_FETCH_ITEMS}"),
                "UID FETCH",
            )
            .await?
            .into_iter()
            .filter(|entry| entry.uid.is_some_and(|uid| uids.contains(&uid)))
            .collect();
            (messages, _) = envelopes_off_runtime(
                fetched,
                EnvelopeContext {
                    folder: folder.to_string(),
                    uidvalidity: server_uidvalidity,
                    source_id: core_source_id,
                    ingested_at: chrono::Utc::now(),
                    receiver: cfg.host.clone(),
                },
            )
            .await?;
        }
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(Some(SyncBatch {
            flag_updates: Vec::new(),
            messages,
            removals: Vec::new(),
            remote_uidvalidity: Some(server_uidvalidity),
            reset_folder: false,
            snapshot_required: false,
            interruption: None,
            next: SyncCheckpoint { cursor: None },
        }))
    }

    async fn folder_uid_cursor(
        &self,
        folder: &str,
    ) -> crate::sync::errors::SyncResult<Option<crate::providers::traits::FolderUidCursor>> {
        let mut session = self.login_session().await?;
        let mailbox = timeout(Self::op_timeout(), session.select(folder))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        // The generation is read on its own: a server that omits UIDNEXT
        // still names the folder's generation.
        Ok(mailbox
            .uid_validity
            .filter(|value| *value != 0)
            .map(|uidvalidity| crate::providers::traits::FolderUidCursor {
                uidvalidity,
                uid_next: mailbox.uid_next.filter(|value| *value != 0),
            }))
    }

    async fn uids_from(
        &self,
        folder: &str,
        uid_next: u32,
    ) -> crate::sync::errors::SyncResult<Option<(u32, Vec<String>)>> {
        let mut session = self.login_session().await?;
        let mailbox = timeout(Self::op_timeout(), session.select(folder))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
        let uidvalidity = mailbox
            .uid_validity
            .filter(|value| *value != 0)
            .ok_or_else(|| {
                format!("imap protocol violation: SELECT {folder} reported no UIDVALIDITY")
            })?;
        let uids = search_uids_from(&mut session, uid_next, Self::op_timeout()).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        let Some(uids) = uids else {
            return Ok(None);
        };
        Ok(Some((
            uidvalidity,
            uids.into_iter().map(|uid| uid.to_string()).collect(),
        )))
    }

    async fn sync_message_state_snapshot(
        &self,
        folder: &str,
    ) -> crate::sync::errors::SyncResult<Option<crate::providers::traits::RemoteMessageStateSnapshot>>
    {
        Ok(self
            .state_snapshot(folder, None, &[])
            .await?
            .map(|flags| flags.snapshot))
    }

    async fn sync_message_state_snapshot_since(
        &self,
        folder: &str,
        baseline: Option<FlagBaseline>,
        owed: &[u32],
    ) -> crate::sync::errors::SyncResult<Option<FlagSnapshot>> {
        self.state_snapshot(folder, baseline, owed).await
    }

    async fn send(&self, message: OutgoingMessage) -> crate::sync::errors::SyncResult<()> {
        self.send_returning_wire_copy(message).await.map(|_| ())
    }

    async fn send_returning_wire_copy(
        &self,
        message: OutgoingMessage,
    ) -> crate::sync::errors::SyncResult<Option<Vec<u8>>> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| "IMAP provider config missing".to_string())?;
        Ok(Some(
            send_via_smtp_returning_wire_copy(&cfg.smtp, message).await?,
        ))
    }

    fn submission_files_sent_copy(&self) -> bool {
        self.config.as_ref().is_some_and(|config| {
            submission_files_sent_copy(
                config.sent_copy,
                &config.smtp.host,
                &config.smtp.username,
                &config.host,
                &config.username,
            )
        })
    }

    async fn set_flags(
        &self,
        _messages: &[MessageRef],
        _flags: FlagUpdate,
    ) -> crate::sync::errors::SyncResult<()> {
        let grouped = Self::message_refs_by_folder(_messages)?;
        if grouped.is_empty() {
            return Ok(());
        }

        let mut session = self.login_session().await?;
        for (folder, group) in grouped {
            let mailbox = Self::select_for_mutation(&mut session, &folder).await?;
            group.validate_generation(&folder, mailbox.uid_validity)?;

            let mut add_flags = Vec::new();
            let mut remove_flags = Vec::new();
            if let Some(read) = _flags.read {
                if read {
                    add_flags.push("\\Seen");
                } else {
                    remove_flags.push("\\Seen");
                }
            }
            if let Some(starred) = _flags.starred {
                if starred {
                    add_flags.push("\\Flagged");
                } else {
                    remove_flags.push("\\Flagged");
                }
            }

            for chunk in Self::uid_chunks(&group.uids) {
                let uid_set = Self::uid_ranges(&chunk);
                if !add_flags.is_empty() {
                    Self::apply_uid_store(
                        &mut session,
                        &uid_set,
                        &format!("+FLAGS.SILENT ({})", add_flags.join(" ")),
                    )
                    .await?;
                }
                if !remove_flags.is_empty() {
                    Self::apply_uid_store(
                        &mut session,
                        &uid_set,
                        &format!("-FLAGS.SILENT ({})", remove_flags.join(" ")),
                    )
                    .await?;
                }
            }
        }

        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn set_workflow_marker(
        &self,
        targets: &[crate::providers::traits::MarkerTarget],
        marker: &crate::providers::traits::WorkflowMarker,
    ) -> crate::sync::errors::SyncResult<crate::providers::traits::WorkflowMarkerReport> {
        use crate::providers::traits::WorkflowMarkerReport;
        // Gmail's IMAP turns keywords into labels of its own; the Gmail API
        // path carries markers for Gmail. An IMAP account on Gmail's host
        // keeps them on the device.
        if self
            .config
            .as_ref()
            .is_some_and(|config| is_gmail_imap_host(&config.host))
        {
            return Ok(WorkflowMarkerReport::refused(targets.len()));
        }
        let plan = plan_marker_writes(targets);
        let wanted = marker.imap_keywords();
        let mut tally = MarkerTally::new(targets.len(), !wanted.is_empty());
        if plan.is_empty() {
            return Ok(tally.report());
        }
        let mut session = self.login_session().await?;
        // One session for every thread of the row, one SELECT per folder.
        for (folder, group) in plan {
            match store_workflow_marker(&mut session, &folder, &group, &wanted, Self::op_timeout())
                .await
            {
                Ok(outcome) => tally.add(&folder, &group, outcome),
                Err(error) => {
                    let _ = timeout(Self::op_timeout(), session.logout()).await;
                    return Err(error.into());
                }
            }
        }
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(tally.report())
    }

    async fn create_folder(&self, path: &str) -> crate::sync::errors::SyncResult<()> {
        let path = path.trim();
        if path.is_empty() {
            return Err("folder name is empty".into());
        }

        let mut session = self.login_session().await?;
        let mut created_path = path.to_string();
        let mut create_result = timeout(Self::op_timeout(), session.create(path))
            .await
            .map_err(|_| format!("imap CREATE {path} timed out"))?
            .map_err(|err| format!("imap CREATE {path} failed: {err}"));

        if create_result
            .as_ref()
            .is_err_and(|error| is_missing_namespace_error(error))
        {
            // A number of Dovecot configurations reject top-level mailboxes
            // and require them below INBOX. LIST tells us the server's actual
            // hierarchy delimiter, so this also works for INBOX/ descendants.
            let inbox = Self::inbox_namespace(&mut session).await;
            if let Some(fallback_path) = inbox.as_ref().and_then(|(name, delimiter)| {
                namespace_retry_folder(
                    create_result.as_ref().expect_err("namespace rejection"),
                    name,
                    delimiter.as_deref(),
                    path,
                )
            }) {
                created_path = fallback_path;
                create_result = timeout(Self::op_timeout(), session.create(created_path.as_str()))
                    .await
                    .map_err(|_| format!("imap CREATE {created_path} timed out"))?
                    .map_err(|err| format!("imap CREATE {created_path} failed: {err}"));
            }
        }
        if let Err(err) = create_result {
            let lower = err.to_ascii_lowercase();
            if !lower.contains("already exists") && !lower.contains("alreadyexists") {
                return Err(err.into());
            }
        }
        // Servers with the SUBSCRIBE extension hide unsubscribed folders from
        // other clients; subscribing keeps the new folder visible everywhere.
        let _ = timeout(Self::op_timeout(), session.subscribe(created_path.as_str())).await;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn rename_folder(
        &self,
        from_path: &str,
        to_path: &str,
    ) -> crate::sync::errors::SyncResult<()> {
        use async_imap::error::Error;

        let from_path = from_path.trim();
        let to_path = to_path.trim();
        if from_path.is_empty() || to_path.is_empty() {
            return Err("folder rename needs both a source and a target".into());
        }

        let mut session = self.login_session().await?;
        let command = format!(
            "RENAME {} {}",
            quoted_mailbox(from_path),
            quoted_mailbox(to_path)
        );
        match timeout(
            Self::op_timeout(),
            read_checked_command(&mut session, &command, |_| {}),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err @ (Error::No(_) | Error::Bad(_) | Error::Validate(_)))) => {
                return Err(format!("imap RENAME {from_path} -> {to_path} failed: {err}").into());
            }
            other => {
                tracing::debug!(?other, "IMAP RENAME outcome could not be confirmed");
                return Err(SyncError::Permanent(
                    crate::db::folders::IMAP_FOLDER_RENAME_UNCONFIRMED.into(),
                ));
            }
        }
        let _ = timeout(Self::op_timeout(), session.subscribe(to_path)).await;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn delete_folder(&self, path: &str, uidvalidity: Option<u32>) -> SyncResult<()> {
        let generation = uidvalidity
            .filter(|value| *value != 0)
            .ok_or_else(|| SyncError::Permanent(FOLDER_DELETE_UNVERIFIED.into()))?;
        if path.trim().is_empty() || path.eq_ignore_ascii_case("INBOX") {
            return Err(SyncError::Permanent(FOLDER_DELETE_UNVERIFIED.into()));
        }

        let mut session = self.login_session().await?;
        delete_empty_mailbox(&mut session, path, generation).await
    }

    async fn move_messages(
        &self,
        messages: &[MessageRef],
        target: &str,
    ) -> crate::sync::errors::SyncResult<()> {
        self.move_messages_with_receipt(messages, target)
            .await
            .map(|_| ())
    }

    async fn move_messages_with_receipt(
        &self,
        messages: &[MessageRef],
        target: &str,
    ) -> crate::sync::errors::SyncResult<MoveReceipt> {
        let target = target.trim();
        if target.is_empty() {
            return Err("imap move target is empty".into());
        }

        let grouped = Self::message_refs_by_folder(messages)?;
        if grouped.is_empty() {
            return Ok(MoveReceipt::default());
        }

        let mut session = self.login_session().await?;
        let receipt = Self::move_messages_on_session(&mut session, grouped, target).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(receipt)
    }

    async fn delete_messages(
        &self,
        _messages: &[MessageRef],
    ) -> crate::sync::errors::SyncResult<()> {
        let grouped = Self::message_refs_by_folder(_messages)?;
        if grouped.is_empty() {
            return Ok(());
        }

        let mut session = self.login_session().await?;
        Self::delete_messages_on_session(&mut session, grouped).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn append_sent(
        &self,
        raw_rfc822: &[u8],
        folder_hint: Option<&str>,
        retry: bool,
    ) -> crate::sync::errors::SyncResult<()> {
        let mut session = self.login_session().await?;
        let folder = folder_hint.unwrap_or("Sent");
        // The literal has to cross the uplink inside the deadline. The flat
        // operation timeout cut large copies off on every attempt, and when
        // the server had stored the copy anyway, the retry filed it twice.
        let append_timeout =
            crate::utils::http::upload_timeout(Self::op_timeout(), raw_rfc822.len());
        let mut ops = ImapSentOps {
            session: &mut session,
            append_timeout,
        };
        file_sent_copy(&mut ops, folder, raw_rfc822, retry).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn save_draft(
        &self,
        raw_rfc822: &[u8],
        folder_hint: Option<&str>,
    ) -> crate::sync::errors::SyncResult<Option<String>> {
        let mut session = self.login_session().await?;
        let folder =
            Self::select_draft_folder(&mut session, folder_hint.unwrap_or("Drafts")).await?;
        timeout(
            Self::op_timeout(),
            session.append(folder.as_str(), Some("(\\Draft)"), None, raw_rfc822),
        )
        .await
        .map_err(|_| format!("imap APPEND {folder} timed out"))?
        .map_err(|err| format!("imap APPEND {folder} failed: {err}"))?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(None)
    }

    async fn upsert_draft(
        &self,
        message: OutgoingMessage,
        remote_draft_id: Option<&str>,
        folder_hint: Option<&str>,
    ) -> crate::sync::errors::SyncResult<Option<UploadedDraft>> {
        let decoded_remote = remote_draft_id.and_then(decode_imap_draft_ref);
        let folder = decoded_remote
            .as_ref()
            .map(|draft| draft.folder.as_str())
            .or(folder_hint)
            .unwrap_or("Drafts");
        let message_id = message
            .message_id_header
            .clone()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| "IMAP draft replacement requires a stable Message-ID".to_string())?;
        let raw = crate::email::build::build_rfc822(&message, None, None)?;
        let mut session = self.login_session().await?;
        let folder = Self::select_draft_folder(&mut session, folder).await?;

        let previous_identifier = decoded_remote
            .as_ref()
            .map(|draft| draft.id.as_str())
            .or(remote_draft_id)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let uploaded = Self::append_replacement_draft(
            &mut session,
            &folder,
            raw.as_bytes(),
            &message_id,
            previous_identifier,
        )
        .await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(Some(uploaded))
    }

    async fn delete_draft(&self, remote_draft_id: &str) -> crate::sync::errors::SyncResult<()> {
        let decoded = decode_imap_draft_ref(remote_draft_id);
        let folder = decoded
            .as_ref()
            .map(|draft| draft.folder.as_str())
            .unwrap_or("Drafts");
        let identifier = decoded
            .as_ref()
            .map(|draft| draft.id.as_str())
            .unwrap_or(remote_draft_id)
            .trim();
        if is_numeric_imap_uid(identifier) {
            return Err(permanent_imap_error(
                "backend.errors.imapDraftUidWithoutValidity",
                folder,
            ));
        }
        let mut session = self.login_session().await?;
        let _folder = Self::select_draft_folder(&mut session, folder).await?;
        Self::delete_selected_draft(&mut session, identifier).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn delete_draft_if_unchanged(
        &self,
        remote_draft_id: &str,
        version: Option<&str>,
    ) -> crate::sync::errors::SyncResult<()> {
        let Some(version) = version else {
            return self.delete_draft(remote_draft_id).await;
        };
        let revision = version
            .split_once(':')
            .and_then(|(validity, uid)| Some((validity.parse().ok()?, uid.parse().ok()?)));
        let (Some((validity, uid)), Some(decoded)) =
            (revision, decode_imap_draft_ref(remote_draft_id))
        else {
            return Ok(());
        };
        let mut session = self.login_session().await?;
        let folder = Self::select_draft_folder(&mut session, &decoded.folder).await?;
        Self::delete_draft_revision(&mut session, &folder, validity, uid).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(())
    }

    async fn remote_draft_version(
        &self,
        remote_draft_id: &str,
    ) -> crate::sync::errors::SyncResult<Option<String>> {
        let Some(decoded) = decode_imap_draft_ref(remote_draft_id) else {
            return Ok(None);
        };
        let mut session = self.login_session().await?;
        let folder = Self::select_draft_folder(&mut session, &decoded.folder).await?;
        let mailbox = timeout(Self::op_timeout(), session.select(folder.as_str()))
            .await
            .map_err(|_| format!("imap SELECT {folder} timed out"))?
            .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
        let uids = Self::find_draft_uids(&mut session, decoded.id.trim()).await?;
        let _ = timeout(Self::op_timeout(), session.logout()).await;
        Ok(Some(match (uids.iter().max(), mailbox.uid_validity) {
            (Some(uid), Some(validity)) => format!("{validity}:{uid}"),
            (None, _) => String::new(),
            _ => return Ok(None),
        }))
    }

    async fn resolve_draft_id(
        &self,
        message_remote_id: &str,
        folder_hint: Option<&str>,
    ) -> crate::sync::errors::SyncResult<Option<String>> {
        if is_numeric_imap_uid(message_remote_id.trim()) {
            return Ok(None);
        }
        Ok(Some(encode_imap_draft_ref(
            folder_hint.unwrap_or("Drafts"),
            message_remote_id,
        )))
    }

    async fn fetch_attachment(
        &self,
        message: &MessageRef,
        remote_part_id: &str,
    ) -> crate::sync::errors::SyncResult<FetchedAttachment> {
        let folder = message.source_folder.as_deref().unwrap_or("INBOX");
        let key = self.attachment_cache_key(folder, message);
        if message
            .source_uidvalidity
            .filter(|value| *value != 0)
            .is_none()
        {
            return Err(
                read_generation_error("backend.errors.imapUidValidityMissing", folder).into(),
            );
        }
        let parts = read_with_pool(
            &READ_SESSIONS,
            &self.session_key(),
            || self.login_session(),
            |session| attachment_parts_on_session(session, &key),
            close_session,
        )
        .await?;

        Ok(parts
            .iter()
            .find(|attachment| attachment.remote_part_id == remote_part_id)
            .map(|attachment| FetchedAttachment {
                filename: attachment.filename.clone(),
                content_type: crate::email::mime_type::normalize_mime_type(
                    &attachment.content_type,
                ),
                bytes: attachment.bytes.clone(),
            })
            .ok_or_else(|| format!("imap attachment part `{remote_part_id}` not found"))?)
    }

    async fn idle(
        &self,
        folder: &str,
        on_event: IdleCallback,
    ) -> crate::sync::errors::SyncResult<()> {
        // The sender stays alive for the call, so this receiver never fires.
        let (_keep, never) = tokio::sync::watch::channel(false);
        self.idle_until_shutdown(folder, on_event, never).await
    }

    async fn idle_until_shutdown(
        &self,
        folder: &str,
        on_event: IdleCallback,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> crate::sync::errors::SyncResult<()> {
        let mut reconnect = IdleReconnectBackoff::default();
        // Held while a connection is up, so quit knows whom to wait for.
        let mut _open = None;
        // One connection serves every round: IDLE is ended with DONE and
        // issued again on the same session. Only a failed round drops it.
        let mut live: Option<async_imap::Session<TlsStream<TcpStream>>> = None;
        loop {
            if *shutdown.borrow() {
                if let Some(session) = live.take() {
                    end_idle_session(session).await;
                }
                return Ok(());
            }
            let session = match live.take() {
                Some(session) => session,
                None => {
                    let mut session = self.login_session().await?;
                    timeout(Self::op_timeout(), session.select(folder))
                        .await
                        .map_err(|_| format!("imap SELECT {folder} timed out"))?
                        .map_err(|err| format!("imap SELECT {folder} failed: {err}"))?;
                    let capabilities = timeout(Self::op_timeout(), session.capabilities())
                        .await
                        .map_err(|_| "imap CAPABILITY timed out".to_string())?
                        .map_err(|err| format!("imap CAPABILITY failed: {err}"))?;
                    if !capabilities.has_str("IDLE") {
                        let _ = timeout(Self::op_timeout(), session.logout()).await;
                        return Err("imap IDLE unavailable: server does not advertise IDLE".into());
                    }
                    _open = self.idle_gauge.as_ref().map(IdleGauge::open);
                    session
                }
            };

            let mut handle = session.idle();
            timeout(Self::op_timeout(), handle.init())
                .await
                .map_err(|_| "imap IDLE init timed out".to_string())?
                .map_err(|error| format!("imap IDLE init failed: {error}"))?;

            // The library restarts its own timer on every `* OK` keepalive, so
            // the refresh deadline is enforced outside it.
            let round = {
                let (wait, _interrupt) = handle.wait_with_timeout(IDLE_REFRESH);
                bounded_idle_wait(IDLE_REFRESH, &mut shutdown, wait).await
            };
            let stopping = round == IdleRound::Shutdown;

            // Always end the IDLE before issuing any other command. A round
            // is healthy only when DONE hands back a reusable session: a BYE
            // reads as pushed data, and DONE then fails.
            let done_wait = if stopping {
                IDLE_SHUTDOWN_STEP
            } else {
                Self::op_timeout()
            };
            let mut healthy = false;
            match timeout(done_wait, handle.done()).await {
                Ok(Ok(session)) if round == IdleRound::Dropped => {
                    end_idle_session(session).await;
                }
                Ok(Ok(session)) if stopping => {
                    end_idle_session(session).await;
                    return Ok(());
                }
                Ok(Ok(session)) => {
                    healthy = true;
                    live = Some(session);
                }
                Ok(Err(error)) => tracing::warn!(target: "idle", %error, "IDLE done failed"),
                Err(_) => tracing::warn!(target: "idle", "IDLE done timed out"),
            }
            if stopping {
                return Ok(());
            }

            if live.is_none() {
                _open = None;
            }

            // Fire the callback after every round, not only on a server event:
            // mail that arrived while the connection was down (laptop standby, Wi-Fi
            // change) would otherwise stay invisible until the next push.
            // Syncs are incremental and serialized, so this is cheap.
            (on_event)(IdleEvent::NewMessages);

            // Only a round the connection did not survive backs off; mail
            // arriving seconds into a round is a healthy round.
            let delay = reconnect.after_round(healthy);
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                // The loop top logs the kept session out.
                Ok(_) = shutdown.wait_for(|stop| *stop) => continue,
            }
            if delay > IDLE_RECONNECT_BASE {
                // Mail delivered during the wait raises no IDLE event on
                // the next connection; only a sync sees it.
                (on_event)(IdleEvent::NewMessages);
            }
        }
    }
}

/// How one IDLE round ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleRound {
    /// The server pushed an update.
    Event,
    /// The refresh timer ran out.
    Refresh,
    /// The stream ended or errored: the connection is unusable.
    Dropped,
    /// The caller asked the loop to stop.
    Shutdown,
}

/// Wait for one IDLE round, but never past `deadline` and not past a shutdown.
async fn bounded_idle_wait(
    deadline: Duration,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    wait: impl std::future::Future<Output = async_imap::error::Result<IdleResponse>>,
) -> IdleRound {
    tokio::select! {
        result = tokio::time::timeout(deadline, wait) => match result {
            Ok(response) => classify_idle_round(response),
            Err(_) => IdleRound::Refresh,
        },
        _ = shutdown.wait_for(|stop| *stop) => IdleRound::Shutdown,
    }
}

/// How long each of DONE and LOGOUT may take once a shutdown was asked for.
const IDLE_SHUTDOWN_STEP: Duration = Duration::from_secs(3);

/// Say goodbye on a session that is out of IDLE, without waiting long.
async fn end_idle_session(mut session: async_imap::Session<TlsStream<TcpStream>>) {
    let _ = timeout(IDLE_SHUTDOWN_STEP, session.logout()).await;
}

/// Satchel never interrupts a wait itself, so `ManualInterrupt` is the
/// library reporting an ended or failed stream.
fn classify_idle_round(result: async_imap::error::Result<IdleResponse>) -> IdleRound {
    match result {
        Ok(IdleResponse::NewData(_)) => IdleRound::Event,
        Ok(IdleResponse::Timeout) => IdleRound::Refresh,
        Ok(IdleResponse::ManualInterrupt) | Err(_) => IdleRound::Dropped,
    }
}

/// The pause before the next IDLE round when the last one was healthy.
const IDLE_RECONNECT_BASE: Duration = Duration::from_millis(500);

/// The longest pause between IDLE rounds that keep ending at once.
const IDLE_RECONNECT_MAX: Duration = Duration::from_secs(120);

/// How long one IDLE runs before it is re-issued, under the 29-minute
/// server limit.
const IDLE_REFRESH: Duration = Duration::from_secs(25 * 60);

/// Spaces out IDLE reconnects while rounds keep failing.
///
/// A dropped connection, an end of stream or an immediate `BYE` make failed
/// rounds. Each one in a row doubles the pause; a healthy round resets it.
#[derive(Debug, Default)]
struct IdleReconnectBackoff {
    failed_rounds: u32,
}

impl IdleReconnectBackoff {
    /// Record a finished round; return the pause before the next one.
    fn after_round(&mut self, healthy: bool) -> Duration {
        if healthy {
            self.failed_rounds = 0;
        } else {
            self.failed_rounds = self.failed_rounds.saturating_add(1);
        }
        IDLE_RECONNECT_BASE
            .saturating_mul(1u32 << self.failed_rounds.min(16))
            .min(IDLE_RECONNECT_MAX)
    }
}

/// Only a tagged NO/BAD is the server refusing the login; a dropped
/// connection must not read as a wrong password.
fn login_error_text(err: &async_imap::error::Error) -> String {
    match err {
        async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => {
            format!("imap login failed: {err}")
        }
        _ => format!("imap login interrupted: {err}"),
    }
}

/// Whether the server's answer to LOGIN says the credentials are wrong: a
/// code-less NO or an authentication code. `[UNAVAILABLE]`, `[ALERT]` and any
/// other code, and any BAD without one, describe the server, not the
/// password, and must not stop automatic sync.
fn login_rejects_credentials(err: &async_imap::error::Error) -> bool {
    const AUTH_CODES: [&str; 3] = ["AUTHENTICATIONFAILED", "AUTHORIZATIONFAILED", "EXPIRED"];
    match err {
        async_imap::error::Error::No(reason) => {
            response_code(reason).is_none_or(|code| AUTH_CODES.contains(&code.as_str()))
        }
        async_imap::error::Error::Bad(reason) => {
            response_code(reason).is_some_and(|code| AUTH_CODES.contains(&code.as_str()))
        }
        _ => false,
    }
}

/// TLS settings shared by every mail transport (IMAP here, POP3 next door).
/// `target` scopes certificate exceptions and pins, and `peer` is the address
/// the socket is connected to.
///
/// The crypto provider is named explicitly rather than left to `rustls`'
/// process-wide default: several dependencies install one, and whichever
/// happens to register first would otherwise decide our cipher suites — a
/// handshake failure that only appears once an unrelated crate is added.
///
/// Trust anchors differ by platform on purpose. Desktop pins the bundled
/// webpki roots; mobile defers to the OS store, because both platforms let the
/// user and an MDM profile install CAs, and mail servers behind a corporate
/// proxy depend on exactly that. Both are wrapped in `MailCertVerifier`, which
/// adds nothing but the record of a rejection and the one pinned exception.
pub fn mail_tls_client_config(
    target: &TlsTarget,
    peer: Option<std::net::IpAddr>,
) -> Result<rustls::ClientConfig, String> {
    // rustls 0.23.48 deprecates the ring provider (no post-quantum groups);
    // we stay on ring on purpose, see above.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    #[cfg(any(target_os = "android", target_os = "ios"))]
    let platform: Arc<dyn rustls::client::danger::ServerCertVerifier> = Arc::new(
        rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|err| {
            format!("failed to configure the mobile platform TLS verifier: {err}")
        })?,
    );
    // The Android check runs Java on the calling thread's stack; see
    // `OwnThreadVerifier` for why it gets a thread of its own.
    #[cfg(target_os = "android")]
    let platform: Arc<dyn rustls::client::danger::ServerCertVerifier> =
        Arc::new(crate::utils::platform_tls::OwnThreadVerifier::new(platform));

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let platform: Arc<dyn rustls::client::danger::ServerCertVerifier> =
        rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(rustls::RootCertStore::from_iter(
                webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
            )),
            provider.clone(),
        )
        .build()
        .map_err(|err| format!("failed to configure the mail TLS verifier: {err}"))?;

    // Records why a certificate was rejected and applies the exceptions and
    // local pins a person granted; see `tls_trust`.
    let verifier = Arc::new(super::tls_trust::MailCertVerifier::new(
        platform,
        target.clone(),
        peer,
    ));
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("failed to configure mail TLS protocol versions: {err}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();

    Ok(config)
}

/// Whether an IMAP failure carries the `TRYCREATE` response code.
///
/// It is a bracketed protocol token (`NO [TRYCREATE] ...`), not prose, so a
/// match on it is a match on the protocol, not on a server's wording.
/// A `NO` on SELECT that says the mailbox does not exist.
fn is_missing_mailbox_response(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "nonexistent",
        "does not exist",
        "doesn't exist",
        "not exist",
        "no such mailbox",
        "unknown mailbox",
        "[trycreate]",
    ]
    .iter()
    .any(|needle| reason.contains(needle))
}

fn is_trycreate_response(error: &str) -> bool {
    error.to_ascii_uppercase().contains("[TRYCREATE]")
}

pub fn parse_header_value(header: &str, key: &str) -> Option<String> {
    parse_raw_header_value(header, key).map(|value| decode_mime_encoded_words(&value))
}

/// The unfolded value of a header, encoded words left as they are.
pub(crate) fn parse_raw_header_value(header: &str, key: &str) -> Option<String> {
    let mut collecting = false;
    let mut value = String::new();

    for raw_line in header.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }

        if line.starts_with(' ') || line.starts_with('\t') {
            if collecting {
                if !value.is_empty() {
                    value.push(' ');
                }
                value.push_str(line.trim());
            }
            continue;
        }

        if collecting {
            break;
        }

        if let Some((name, line_value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case(key) {
                collecting = true;
                value.push_str(line_value.trim());
            }
        }
    }

    collecting.then_some(value)
}

pub fn parse_from_address(header: &str) -> Option<String> {
    let raw = parse_header_value(header, "From")?;
    if let Some(address) = extract_email_address(&raw) {
        return Some(address);
    }

    Some(raw.trim().to_string())
}

pub fn parse_from_name(header: &str) -> Option<String> {
    let raw = parse_header_value(header, "From")?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(start) = trimmed.find('<') {
        if let Some(display) = clean_mailbox_display_name(&trimmed[..start]) {
            return Some(display);
        }
    }

    if extract_email_address(trimmed).is_some() {
        return None;
    }

    Some(trimmed.to_string())
}

pub fn parse_header_address_list(header: &str, key: &str) -> Vec<String> {
    let Some(raw) = parse_header_value(header, key) else {
        return vec![];
    };

    parse_address_list_tokens(&raw, AddressListDecodeStrategy::AlreadyDecoded)
}

pub fn split_references(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[derive(Debug, Default)]
pub struct ParsedBody {
    pub text: Option<String>,
    pub html: Option<String>,
    /// Raw VCALENDAR content from `text/calendar` parts. Surfaced separately so
    /// the user-visible body stays clean while the calendar pipeline still picks
    /// up the invitation.
    pub calendar: Option<String>,
    pub smime_encrypted: Option<Vec<u8>>,
    pub smime_signed: Option<Vec<u8>>,
    pub pgp_signed: Option<Vec<u8>>,
    pub attachments: Vec<RemoteAttachment>,
    pub trust: super::traits::MessageTrust,
}

/// Whether a parsed part carries its bytes along in the payload.
///
/// The two body parsers need different answers, and the difference is not a
/// preference: it is whether the bytes exist anywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbedPolicy {
    /// Everything. Used on a decrypted payload, whose attachments live only in
    /// that plaintext — the server holds one encrypted part, not these. Drop
    /// the bytes here and an attachment on encrypted mail becomes unopenable.
    All,
    /// Inline parts, because a `cid:` reference resolves against nothing else,
    /// and `text/calendar`, because the invite is read straight out of the
    /// payload. The rest is fetched on demand by `remote_part_id`; embedding it
    /// would hold the decoded bytes and a base64 string a third larger at once.
    InlineAndInvites,
}

fn attachment_should_embed(attachment: &ParsedAttachment, policy: EmbedPolicy) -> bool {
    match policy {
        EmbedPolicy::All => true,
        EmbedPolicy::InlineAndInvites => {
            attachment.is_inline
                || attachment
                    .content_type
                    .to_ascii_lowercase()
                    .starts_with("text/calendar")
        }
    }
}

/// Build the wire attachment under a stated policy.
///
/// Both parsers built this struct by hand, which is how the policy came to be
/// written twice — and how a change to one of them could quietly not reach the
/// other.
fn remote_attachment_from(attachment: ParsedAttachment, policy: EmbedPolicy) -> RemoteAttachment {
    let content_base64 = attachment_should_embed(&attachment, policy)
        .then(|| base64::engine::general_purpose::STANDARD.encode(&attachment.bytes));
    RemoteAttachment {
        remote_part_id: attachment.remote_part_id,
        filename: attachment.filename,
        content_type: attachment.content_type,
        size: Some(i64::try_from(attachment.bytes.len()).unwrap_or(i64::MAX)),
        content_id: attachment.content_id,
        is_inline: attachment.is_inline,
        content_base64,
    }
}

/// Parse the body of a complete RFC822 message while retaining any exact
/// RFC3156 bundle needed for detached-signature verification.
pub fn parse_raw_message_body(raw: &[u8]) -> ParsedBody {
    let (header, body) = split_header_and_body(raw);
    let header = String::from_utf8_lossy(header);
    let content_type = parse_header_value(&header, "Content-Type")
        .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
    let transfer_encoding = parse_header_value(&header, "Content-Transfer-Encoding")
        .unwrap_or_else(|| "8bit".to_string());
    let mut parsed = parse_body_part(&content_type, &transfer_encoding, body, 0);
    parsed.trust = root_crypto_trust(&content_type, &parsed);
    parsed.attachments = parse_attachments_from_body(&content_type, &transfer_encoding, body)
        .into_iter()
        .map(|attachment| remote_attachment_from(attachment, EmbedPolicy::All))
        .collect();
    parsed
}

#[derive(Debug, Default)]
struct ExtractedImapEmail {
    text: Option<String>,
    html: Option<String>,
    attachments: Vec<RemoteAttachment>,
}

fn parse_extracted_imap_email(
    header: &str,
    body: Option<&[u8]>,
    source_id: SourceId,
    mailbox: &str,
    uid_validity: u32,
    uid: u32,
) -> Option<ExtractedImapEmail> {
    if uid == 0 || uid_validity == 0 {
        return None;
    }
    let identity = imap_message_identity(source_id, mailbox, uid_validity, uid);
    let mut raw = Vec::with_capacity(header.len() + body.map_or(0, <[u8]>::len) + 4);
    raw.extend_from_slice(header.as_bytes());
    if !header.ends_with("\r\n") {
        raw.extend_from_slice(b"\r\n");
    }
    raw.extend_from_slice(b"\r\n");
    if let Some(body) = body {
        raw.extend_from_slice(body);
    }

    let parsed = parse_core_rfc822(
        &raw,
        MimeContext::new(
            identity,
            chrono::Utc::now(),
            "imap",
            format!("{uid_validity}/{uid}"),
        ),
    )
    .ok()?;
    parsed
        .message()
        .extensions()
        .get::<EmailMetadata>()
        .ok()??;
    let attachments = parsed
        .email()
        .attachments()
        .iter()
        .map(|attachment| {
            let bytes = parsed.materialize(&attachment.content);
            RemoteAttachment {
                remote_part_id: attachment.part_id.clone(),
                filename: attachment.filename.clone(),
                content_type: crate::email::mime_type::normalize_mime_type(&attachment.media_type),
                size: bytes.and_then(|bytes| i64::try_from(bytes.len()).ok()),
                content_id: attachment.content_id.clone(),
                is_inline: attachment.inline,
                content_base64: attachment.inline.then(|| {
                    base64::engine::general_purpose::STANDARD.encode(bytes.unwrap_or_default())
                }),
            }
        })
        .collect();
    Some(ExtractedImapEmail {
        text: parsed.email().text_body().map(ToString::to_string),
        html: parsed.email().html_body().map(ToString::to_string),
        attachments,
    })
}

fn merge_extracted_imap_fallback(
    parsed_body: &mut ParsedBody,
    extracted: Option<ExtractedImapEmail>,
) {
    let Some(extracted) = extracted else {
        return;
    };
    if !parsed_body.trust.root_crypto {
        if parsed_body.text.is_none() {
            parsed_body.text = extracted.text;
        }
        if parsed_body.html.is_none() {
            parsed_body.html = extracted.html;
        }
    }
    // A signed root's attachments are its signed entity's; another parser's
    // list is not bound to that entity.
    if parsed_body.attachments.is_empty() && !parsed_body.trust.signed_binding {
        parsed_body.attachments = extracted.attachments;
        if parsed_body.trust.root_crypto {
            parsed_body.attachments.retain(|attachment| {
                !signed_mime::is_signature_media_type(&attachment.content_type)
            });
        }
    }
}

/// How long a message's parsed parts stay in memory.
///
/// Opening the second attachment of a mail is one click away; a message nobody
/// has touched for a minute is not worth the bytes.
const ATTACHMENT_PART_CACHE_TTL: Duration = Duration::from_secs(60);

/// Total decoded bytes the cache will hold on to.
///
/// A mail with five 10 MB parts is the case this exists for, so the budget sits
/// above it. Anything larger is still served — it is simply not retained.
const ATTACHMENT_PART_CACHE_BUDGET: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttachmentCacheKey {
    account: String,
    folder: String,
    uidvalidity: Option<u32>,
    remote_id: String,
}

struct CachedAttachmentParts {
    key: AttachmentCacheKey,
    parts: Arc<Vec<ParsedAttachment>>,
    bytes: usize,
    stored_at: Instant,
}

/// Parsed parts of the last few messages whose attachments were opened.
///
/// Process-wide rather than per provider: `attachment_bytes` builds a fresh
/// provider for every part it resolves, so an instance-level cache would never
/// see a second hit.
static ATTACHMENT_PART_CACHE: std::sync::Mutex<Vec<CachedAttachmentParts>> =
    std::sync::Mutex::new(Vec::new());

fn attachment_part_cache() -> std::sync::MutexGuard<'static, Vec<CachedAttachmentParts>> {
    ATTACHMENT_PART_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn cached_attachment_parts(
    key: &AttachmentCacheKey,
    now: Instant,
) -> Option<Arc<Vec<ParsedAttachment>>> {
    let mut cache = attachment_part_cache();
    cache.retain(|entry| now.duration_since(entry.stored_at) <= ATTACHMENT_PART_CACHE_TTL);
    cache
        .iter()
        .find(|entry| entry.key == *key)
        .map(|entry| entry.parts.clone())
}

fn store_attachment_parts(
    key: &AttachmentCacheKey,
    parts: &Arc<Vec<ParsedAttachment>>,
    now: Instant,
) {
    let bytes = parts.iter().map(|part| part.bytes.len()).sum::<usize>();
    if bytes > ATTACHMENT_PART_CACHE_BUDGET {
        return;
    }
    let mut cache = attachment_part_cache();
    cache.retain(|entry| {
        entry.key != *key && now.duration_since(entry.stored_at) <= ATTACHMENT_PART_CACHE_TTL
    });
    cache.push(CachedAttachmentParts {
        key: key.clone(),
        parts: parts.clone(),
        bytes,
        stored_at: now,
    });
    // Oldest first, so the message someone is clicking through survives.
    while cache.len() > 1
        && cache.iter().map(|entry| entry.bytes).sum::<usize>() > ATTACHMENT_PART_CACHE_BUDGET
    {
        cache.remove(0);
    }
}

#[derive(Debug, Clone)]
struct ParsedAttachment {
    remote_part_id: String,
    filename: Option<String>,
    content_type: String,
    content_id: Option<String>,
    is_inline: bool,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct ParsedRawEmail {
    pub subject: String,
    pub from_address: String,
    pub from_name: Option<String>,
    pub to_addresses: Vec<String>,
    pub cc_addresses: Vec<String>,
    pub date_rfc3339: String,
    pub message_id_header: String,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    pub attachments: Vec<ParsedRawAttachment>,
    pub raw_headers: String,
}

#[derive(Debug, Clone)]
pub struct ParsedRawAttachment {
    pub remote_part_id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub bytes: Vec<u8>,
}

pub fn parse_raw_rfc822(raw: &[u8]) -> Result<ParsedRawEmail, String> {
    let (header_bytes, body) = split_header_and_body(raw);
    // Headers stay lossy on purpose: RFC 5322 makes them ASCII, anything else
    // arrives RFC 2047 encoded, and undeclared 8-bit bytes in a header are
    // common enough that refusing the message would be worse. Bodies are the
    // part that must survive as bytes — see `decode_part_content`.
    let header = String::from_utf8_lossy(header_bytes);
    let header = header.as_ref();
    if header.trim().is_empty() {
        return Err("message has no RFC822 headers".to_string());
    }
    let content_type = parse_header_value(header, "Content-Type")
        .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
    let transfer_encoding = parse_header_value(header, "Content-Transfer-Encoding")
        .unwrap_or_else(|| "8bit".to_string());
    let parsed = parse_body_part(&content_type, &transfer_encoding, body, 0);
    let attachments = parse_attachments_from_body(&content_type, &transfer_encoding, body)
        .into_iter()
        .map(|attachment| ParsedRawAttachment {
            remote_part_id: attachment.remote_part_id,
            filename: attachment.filename,
            content_type: attachment.content_type,
            content_id: attachment.content_id,
            is_inline: attachment.is_inline,
            bytes: attachment.bytes,
        })
        .collect::<Vec<_>>();

    Ok(ParsedRawEmail {
        subject: parse_header_value(header, "Subject").unwrap_or_else(|| "(no subject)".into()),
        from_address: parse_from_address(header).unwrap_or_else(|| "unknown@import.local".into()),
        from_name: parse_from_name(header),
        to_addresses: parse_header_address_list(header, "To"),
        cc_addresses: parse_header_address_list(header, "Cc"),
        date_rfc3339: parse_message_date(header, None, chrono::Utc::now()),
        message_id_header: parse_header_value(header, "Message-ID")
            .unwrap_or_else(|| format!("<import-{}@satchel.local>", uuid::Uuid::new_v4())),
        body_text: parsed.text,
        body_html: parsed.html,
        attachments,
        raw_headers: header.to_string(),
    })
}

pub fn parse_message_body(header: &str, raw_text: Option<&[u8]>) -> ParsedBody {
    let Some(bytes) = raw_text else {
        return ParsedBody::default();
    };
    if bytes.is_empty() {
        return ParsedBody::default();
    }

    let content_type = parse_header_value(header, "Content-Type")
        .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
    let transfer_encoding = parse_header_value(header, "Content-Transfer-Encoding")
        .unwrap_or_else(|| "8bit".to_string());
    let effective_content_type = effective_body_content_type(&content_type, bytes);
    let parse_content_type = effective_content_type.as_deref().unwrap_or(&content_type);
    let mut parsed = parse_body_part(parse_content_type, &transfer_encoding, bytes, 0);
    parsed.trust = root_crypto_trust(parse_content_type, &parsed);
    parsed.attachments = parse_attachments_from_body(parse_content_type, &transfer_encoding, bytes)
        .into_iter()
        .map(|attachment| remote_attachment_from(attachment, EmbedPolicy::InlineAndInvites))
        .collect();
    parsed
}

pub fn parse_mime_body_fragment(raw_body: &str) -> Option<(Option<String>, Option<String>)> {
    let boundary = detect_leading_multipart_boundary(raw_body.as_bytes())?;
    let content_type = format!("multipart/mixed; boundary=\"{boundary}\"");
    let parsed = parse_body_part(&content_type, "8bit", raw_body.as_bytes(), 0);
    if parsed.text.is_some() || parsed.html.is_some() {
        Some((parsed.text, parsed.html))
    } else {
        None
    }
}

fn effective_body_content_type(content_type: &str, raw_body: &[u8]) -> Option<String> {
    let lowered = content_type.to_ascii_lowercase();
    if lowered.starts_with("multipart/") {
        return None;
    }
    detect_leading_multipart_boundary(raw_body)
        .map(|boundary| format!("multipart/mixed; boundary=\"{boundary}\""))
}

fn parse_body_part(
    content_type: &str,
    transfer_encoding: &str,
    raw_body: &[u8],
    depth: usize,
) -> ParsedBody {
    const MAX_DEPTH: usize = 10;
    if depth > MAX_DEPTH {
        return ParsedBody::default();
    }

    let lowered_content_type = content_type.to_ascii_lowercase();
    if is_pkcs7_mime(&lowered_content_type) {
        let decoded = decode_part_bytes(raw_body, transfer_encoding);
        return if pkcs7_is_enveloped(content_type, &lowered_content_type) {
            ParsedBody {
                text: None,
                html: None,
                calendar: None,
                smime_encrypted: Some(decoded),
                smime_signed: None,
                pgp_signed: None,
                trust: Default::default(),
                attachments: Vec::new(),
            }
        } else {
            ParsedBody {
                text: None,
                html: None,
                calendar: None,
                smime_encrypted: None,
                smime_signed: Some(decoded),
                pgp_signed: None,
                trust: Default::default(),
                attachments: Vec::new(),
            }
        };
    }

    if lowered_content_type.starts_with("message/rfc822") {
        // Only the transfer encoding is undone here. The embedded message
        // declares its own charset per part, so decoding it with the enclosing
        // part's charset first would destroy exactly what those headers exist
        // to describe.
        let decoded = decode_part_bytes(raw_body, transfer_encoding);
        let (embedded_header, embedded_body) = split_header_and_body(&decoded);
        let embedded_header = String::from_utf8_lossy(embedded_header);
        let embedded_content_type = parse_header_value(&embedded_header, "Content-Type")
            .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
        let embedded_encoding = parse_header_value(&embedded_header, "Content-Transfer-Encoding")
            .unwrap_or_else(|| "8bit".to_string());
        let nested = parse_body_part(
            &embedded_content_type,
            &embedded_encoding,
            embedded_body,
            depth + 1,
        );
        if nested.text.is_some() || nested.html.is_some() {
            return nested;
        }

        let charset = extract_header_param(content_type, "charset")
            .unwrap_or_else(|| "utf-8".to_string())
            .to_ascii_lowercase();
        let fallback = normalize_body_text(&decode_bytes_with_charset(&decoded, &charset));
        return if fallback.is_empty() {
            ParsedBody::default()
        } else {
            ParsedBody {
                text: Some(fallback),
                html: None,
                calendar: None,
                smime_encrypted: None,
                smime_signed: None,
                pgp_signed: None,
                trust: Default::default(),
                attachments: Vec::new(),
            }
        };
    }

    if lowered_content_type.starts_with("multipart/") {
        let signed_container = lowered_content_type.starts_with("multipart/signed");
        if signed_container && SignedProtocol::declared(content_type).is_some() {
            if let Some(parsed) = parse_signed_body(content_type, raw_body, depth) {
                return parsed;
            }
        }
        if lowered_content_type.starts_with("multipart/encrypted")
            && lowered_content_type.contains("application/pgp-encrypted")
        {
            if depth != 0 {
                return ParsedBody::default();
            }
            let sections = extract_header_param(content_type, "boundary")
                .map(|boundary| split_multipart_sections(raw_body, &boundary))
                .unwrap_or_default();
            if sections.len() != 2 {
                return ParsedBody::default();
            }
            let (header, ciphertext) = split_header_and_body(sections[1]);
            let header = String::from_utf8_lossy(header);
            let encoding = parse_header_value(&header, "Content-Transfer-Encoding")
                .unwrap_or_else(|| "8bit".into());
            return ParsedBody {
                text: Some(
                    String::from_utf8_lossy(&decode_part_bytes(ciphertext, &encoding))
                        .trim()
                        .to_string(),
                ),
                ..Default::default()
            };
        }
        if let Some(boundary) = extract_header_param(content_type, "boundary") {
            let mut parsed = ParsedBody::default();
            for section in split_multipart_sections(raw_body, &boundary) {
                let (part_header, part_body) = split_header_and_body(section);
                let part_header = String::from_utf8_lossy(part_header);
                let part_type = parse_header_value(&part_header, "Content-Type")
                    .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
                let part_disposition = parse_header_value(&part_header, "Content-Disposition")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let part_encoding = parse_header_value(&part_header, "Content-Transfer-Encoding")
                    .unwrap_or_else(|| "8bit".to_string());

                let lowered_part = part_type.to_ascii_lowercase();

                // text/calendar deserves first-class handling — it shows up either
                // inline (Outlook/Exchange/Gmail invites) or as an attachment with
                // Content-Disposition: attachment (some Office365 setups).
                if lowered_part.starts_with("text/calendar") && parsed.calendar.is_none() {
                    let decoded = decode_part_content(part_body, &part_encoding, &part_type);
                    let normalized = normalize_body_text(&decoded);
                    if !normalized.is_empty() {
                        parsed.calendar = Some(normalized);
                    }
                    continue;
                }

                if part_disposition.contains("attachment") {
                    continue;
                }

                let nested = parse_body_part(&part_type, &part_encoding, part_body, depth + 1);
                if nested.text.is_some()
                    || nested.html.is_some()
                    || nested.calendar.is_some()
                    || nested.smime_encrypted.is_some()
                    || nested.smime_signed.is_some()
                    || nested.pgp_signed.is_some()
                {
                    merge_parsed_body(&mut parsed, nested);
                    continue;
                }
                // An inline image is the attachment scan's; decoding it here
                // only to discard it doubled the cost of every such message.
                if !lowered_part.starts_with("text/") {
                    continue;
                }

                let decoded = decode_part_content(part_body, &part_encoding, &part_type);
                let normalized = normalize_body_text(&decoded);
                if normalized.is_empty() {
                    continue;
                }

                if lowered_part.starts_with("text/plain")
                    || (lowered_part.starts_with("text/")
                        && !lowered_part.starts_with("text/html")
                        && parsed.text.is_none())
                {
                    if parsed.text.is_none() {
                        parsed.text = Some(normalized);
                    }
                } else if lowered_part.starts_with("text/html") && parsed.html.is_none() {
                    parsed.html = Some(normalized);
                }
            }

            if parsed.text.is_none() && parsed.html.is_none() {
                let fallback = normalize_body_text(&decode_part_content(
                    raw_body,
                    transfer_encoding,
                    content_type,
                ));
                if !fallback.is_empty() {
                    parsed.text = Some(fallback);
                }
            }
            if signed_container {
                // The strict splitter did not take this container, so it is
                // shown like any multipart, unsigned. A signature found inside
                // covers one nested entity, never what the walk above shows.
                parsed.smime_signed = None;
                parsed.pgp_signed = None;
            }
            return parsed;
        }
    }

    if !lowered_content_type.starts_with("text/") {
        return ParsedBody::default();
    }

    let decoded = decode_part_content(raw_body, transfer_encoding, content_type);
    let normalized = normalize_body_text(&decoded);
    if normalized.is_empty() {
        return ParsedBody::default();
    }

    if lowered_content_type.starts_with("text/html") {
        ParsedBody {
            text: None,
            html: Some(normalized),
            calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            attachments: Vec::new(),
        }
    } else if lowered_content_type.starts_with("text/calendar") {
        ParsedBody {
            text: None,
            html: None,
            calendar: Some(normalized),
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            attachments: Vec::new(),
        }
    } else {
        ParsedBody {
            text: Some(normalized),
            html: None,
            calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            attachments: Vec::new(),
        }
    }
}

/// Display exactly the entity a `multipart/signed` signature covers, and keep
/// the bundle that verification later reads it back from.
///
/// Both sides take the entity from `signed_mime`. What it refuses comes back
/// as `None` and is shown as an unsigned multipart, so no signature state can
/// attach to it. At the root, the result is marked as bound: its body is the
/// signed entity's display, written together with its bundle.
fn parse_signed_body(content_type: &str, raw_body: &[u8], depth: usize) -> Option<ParsedBody> {
    let parts = signed_mime::split(content_type, raw_body).ok()?;
    let mut bundle = format!("Content-Type: {content_type}\r\n\r\n").into_bytes();
    bundle.extend_from_slice(raw_body);
    // Verification splits the stored bundle, not this body. Show nothing it
    // would not find there byte for byte.
    if signed_mime::split_bundle(&bundle).map(|stored| stored.entity) != Ok(parts.entity) {
        return None;
    }

    let mut parsed = display_signed_entity(parts.entity, depth + 1);
    parsed.smime_encrypted = None;
    parsed.smime_signed = None;
    parsed.pgp_signed = None;
    parsed.trust = super::traits::MessageTrust {
        signed_binding: depth == 0,
        ..Default::default()
    };
    match parts.protocol {
        SignedProtocol::OpenPgp => parsed.pgp_signed = Some(bundle),
        SignedProtocol::Smime => parsed.smime_signed = Some(bundle),
    }
    Some(parsed)
}

/// What the reader is shown of a signed entity: its headers name the type
/// and transfer encoding of the content that follows them.
pub(crate) fn display_signed_entity(entity: &[u8], depth: usize) -> ParsedBody {
    let (part_header, part_body) = signed_mime::entity_header_and_body(entity);
    let part_header = String::from_utf8_lossy(part_header);
    let part_type = parse_header_value(&part_header, "Content-Type")
        .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
    let part_encoding = parse_header_value(&part_header, "Content-Transfer-Encoding")
        .unwrap_or_else(|| "8bit".to_string());
    parse_body_part(&part_type, &part_encoding, part_body, depth)
}

pub(super) fn root_crypto_trust(
    content_type: &str,
    body: &ParsedBody,
) -> super::traits::MessageTrust {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let text = body.text.as_deref().unwrap_or_default().trim();
    let inline = mime == "text/plain" && body.html.is_none();
    let root_inline_signature = inline
        && text.starts_with("-----BEGIN PGP SIGNED MESSAGE-----")
        && text.ends_with("-----END PGP SIGNATURE-----");
    let root_encryption = body.smime_encrypted.is_some()
        && matches!(
            mime.as_str(),
            "application/pkcs7-mime" | "application/x-pkcs7-mime"
        )
        || ((inline || mime == "multipart/encrypted")
            && text.starts_with("-----BEGIN PGP MESSAGE-----")
            && text.ends_with("-----END PGP MESSAGE-----"));
    // Only the strict splitter, run on this very root, makes it signed. A
    // bundle found anywhere else signs a nested entity, never the message.
    let signed_binding = mime == "multipart/signed"
        && body.trust.signed_binding
        && (body.smime_signed.is_some() || body.pgp_signed.is_some());
    let root_crypto = root_encryption
        || root_inline_signature
        || signed_binding
        || (matches!(
            mime.as_str(),
            "application/pkcs7-mime" | "application/x-pkcs7-mime"
        ) && body.smime_signed.is_some());
    super::traits::MessageTrust {
        root_crypto,
        root_encryption,
        root_inline_signature,
        signed_binding,
        ..Default::default()
    }
}

/// Whether a walk offers files of a signature type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignatureFiles {
    /// No: the walk lists what a parse of the message lists.
    Skip,
    /// Those inside the walked entity, sent as files: the detached signature
    /// of a download. A signature part beside an entity is never reached.
    Keep,
}

/// The attachments of a stored bundle's signed entity, bytes included: the
/// parts verification reads, found the way a parse of the message finds them.
pub fn signed_entity_attachments(
    bundle: &[u8],
) -> Result<Vec<RemoteAttachment>, signed_mime::SignedMimeError> {
    entity_attachments(bundle, SignatureFiles::Skip)
}

fn entity_attachments(
    bundle: &[u8],
    signature_files: SignatureFiles,
) -> Result<Vec<RemoteAttachment>, signed_mime::SignedMimeError> {
    let parts = signed_mime::split_bundle(bundle)?;
    let (header, body) = signed_mime::entity_header_and_body(parts.entity);
    let mut counter = 0usize;
    let mut found = Vec::new();
    collect_section_attachments(header, body, 0, signature_files, &mut counter, &mut found);
    Ok(found
        .into_iter()
        .map(|attachment| remote_attachment_from(attachment, EmbedPolicy::All))
        .collect())
}

/// What a provider's attachment size counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderSize {
    /// The part's decoded bytes, as Gmail reports them.
    Decoded,
    /// Something else: Graph sizes its own attachment item.
    Unrelated,
}

/// Keep only the attachments a provider listed by its own parse that match a
/// part of the signed entity, under a root the strict splitter took as signed.
///
/// The provider knows a part by headers nobody signed and serves it by its
/// own id. Each listed attachment has to match an entity part no other one
/// took: type and file name, Content-ID where both name one, size where the
/// provider counts decoded bytes, bytes where it sent them. It then carries
/// that part's description and bytes, so a download serves what the
/// signature covers. A signature part under any name, and a part the entity
/// does not hold, are not listed; neither is anything when the bundle does
/// not split.
pub(super) fn bind_to_signed_entity(
    attachments: &mut Vec<RemoteAttachment>,
    trust: &super::traits::MessageTrust,
    bundle: Option<&[u8]>,
    sizes: ProviderSize,
) {
    if !trust.signed_binding {
        return;
    }
    let listed = std::mem::take(attachments);
    let Some(mut entity) =
        bundle.and_then(|bundle| entity_attachments(bundle, SignatureFiles::Keep).ok())
    else {
        return;
    };
    for attachment in listed {
        let Some(index) = entity
            .iter()
            .position(|part| same_part(&attachment, part, sizes))
        else {
            continue;
        };
        attachments.push(RemoteAttachment {
            remote_part_id: attachment.remote_part_id,
            ..entity.remove(index)
        });
    }
}

fn same_part(listed: &RemoteAttachment, part: &RemoteAttachment, sizes: ProviderSize) -> bool {
    use crate::email::mime_type::normalize_mime_type;
    let decoded = |payload: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(payload)
            .ok()
    };
    normalize_mime_type(&listed.content_type) == normalize_mime_type(&part.content_type)
        && listed.filename == part.filename
        && match (listed.content_id.as_deref(), part.content_id.as_deref()) {
            (Some(listed), Some(part)) => listed.trim_matches(['<', '>']) == part,
            _ => true,
        }
        && (sizes == ProviderSize::Unrelated || listed.size.is_none() || listed.size == part.size)
        && listed.content_base64.as_deref().is_none_or(|payload| {
            decoded(payload).is_some()
                && decoded(payload) == part.content_base64.as_deref().and_then(decoded)
        })
}

fn merge_parsed_body(target: &mut ParsedBody, candidate: ParsedBody) {
    if target.text.is_none() {
        target.text = candidate.text;
    }
    if target.html.is_none() {
        target.html = candidate.html;
    }
    if target.calendar.is_none() {
        target.calendar = candidate.calendar;
    }

    if target.smime_signed.is_none() {
        target.smime_signed = candidate.smime_signed;
    }
    if target.pgp_signed.is_none() {
        target.pgp_signed = candidate.pgp_signed;
    }
    target.attachments.extend(candidate.attachments);
}

fn parse_attachments_from_body(
    content_type: &str,
    transfer_encoding: &str,
    raw_body: &[u8],
) -> Vec<ParsedAttachment> {
    let mut out = Vec::new();
    let mut counter = 0usize;
    collect_attachment_parts(
        content_type,
        transfer_encoding,
        raw_body,
        None,
        None,
        0,
        SignatureFiles::Skip,
        &mut counter,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_attachment_parts(
    content_type: &str,
    transfer_encoding: &str,
    raw_body: &[u8],
    disposition: Option<&str>,
    content_id: Option<String>,
    depth: usize,
    signature_files: SignatureFiles,
    counter: &mut usize,
    out: &mut Vec<ParsedAttachment>,
) {
    const MAX_DEPTH: usize = 10;
    if depth > MAX_DEPTH {
        return;
    }

    let lowered_content_type = content_type.to_ascii_lowercase();
    if lowered_content_type.starts_with("multipart/") {
        // A signed body offers the attachments of the entity its signature
        // covers, as the display path splits it. The signature part's own
        // headers are not signed and name nothing to open.
        if lowered_content_type.starts_with("multipart/signed") {
            if let Ok(parts) = signed_mime::split(content_type, raw_body) {
                let (part_header, part_body) = signed_mime::entity_header_and_body(parts.entity);
                collect_section_attachments(
                    part_header,
                    part_body,
                    depth,
                    signature_files,
                    counter,
                    out,
                );
                return;
            }
        }
        if let Some(boundary) = extract_header_param(content_type, "boundary") {
            for section in split_multipart_sections(raw_body, &boundary) {
                let (part_header, part_body) = split_header_and_body(section);
                collect_section_attachments(
                    part_header,
                    part_body,
                    depth,
                    signature_files,
                    counter,
                    out,
                );
            }
        }
        return;
    }

    if lowered_content_type.starts_with("message/rfc822") {
        if let Some(filename) = attached_message_filename(content_type, disposition) {
            *counter += 1;
            let bytes = decode_part_bytes(raw_body, transfer_encoding);
            out.push(ParsedAttachment {
                remote_part_id: format!("mime-{counter}"),
                filename: Some(filename),
                content_type: "message/rfc822".to_string(),
                content_id,
                is_inline: false,
                bytes,
            });
            return;
        }

        let decoded = decode_part_bytes(raw_body, transfer_encoding);
        let (embedded_header, embedded_body) = split_header_and_body(&decoded);
        let embedded_header = String::from_utf8_lossy(embedded_header);
        let embedded_content_type = parse_header_value(&embedded_header, "Content-Type")
            .unwrap_or_else(|| "text/plain; charset=utf-8".to_string());
        let embedded_encoding = parse_header_value(&embedded_header, "Content-Transfer-Encoding")
            .unwrap_or_else(|| "8bit".to_string());
        collect_attachment_parts(
            &embedded_content_type,
            &embedded_encoding,
            embedded_body,
            disposition,
            content_id,
            depth + 1,
            signature_files,
            counter,
            out,
        );
        return;
    }

    let Some(LeafAttachment {
        filename,
        is_inline,
    }) = leaf_attachment(
        content_type,
        disposition,
        content_id.is_some(),
        signature_files,
    )
    else {
        return;
    };

    let bytes = decode_part_bytes(raw_body, transfer_encoding);
    if is_tnef_part(&lowered_content_type, filename.as_deref()) {
        let expanded = expand_tnef_attachments(&bytes, counter);
        if !expanded.is_empty() {
            out.extend(expanded);
            return;
        }
    }

    *counter += 1;
    out.push(ParsedAttachment {
        remote_part_id: format!("mime-{counter}"),
        filename,
        content_type: crate::email::mime_type::normalize_mime_type(content_type),
        content_id,
        is_inline,
        bytes,
    });
}

/// The file name a `message/rfc822` part is kept under, `None` when the
/// attachment scan descends into it instead.
fn attached_message_filename(content_type: &str, disposition: Option<&str>) -> Option<String> {
    let filename = extract_filename_param(disposition.unwrap_or_default())
        .or_else(|| extract_filename_param(content_type))
        .map(|value| decode_mime_encoded_words(&value));
    let lowered_disposition = disposition.unwrap_or_default().to_ascii_lowercase();
    (lowered_disposition.contains("attachment") || filename.is_some())
        .then(|| filename.unwrap_or_else(|| "attached-message.eml".to_string()))
}

struct LeafAttachment {
    filename: Option<String>,
    is_inline: bool,
}

/// The first token of a `Content-Disposition`, lowercased.
fn disposition_type(disposition: Option<&str>) -> String {
    disposition
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// The name and inline flag a leaf part carries when it is kept as a file.
fn attachment_leaf(
    content_type: &str,
    disposition: Option<&str>,
    has_content_id: bool,
) -> LeafAttachment {
    let filename = extract_filename_param(disposition.unwrap_or_default())
        .or_else(|| extract_filename_param(content_type))
        .map(|value| decode_mime_encoded_words(&value));
    let disposition_type = disposition_type(disposition);
    // Outlook gives regular image attachments a Content-ID too. An explicit
    // attachment disposition takes precedence over that inline-image hint.
    let is_inline = disposition_type == "inline"
        || (disposition_type != "attachment"
            && has_content_id
            && content_type.to_ascii_lowercase().starts_with("image/"));
    LeafAttachment {
        filename,
        is_inline,
    }
}

/// How the attachment scan keeps a leaf part of synced mail, `None` when it
/// leaves the part to the body or skips it.
fn leaf_attachment(
    content_type: &str,
    disposition: Option<&str>,
    has_content_id: bool,
    signature_files: SignatureFiles,
) -> Option<LeafAttachment> {
    let lowered_content_type = content_type.to_ascii_lowercase();
    let leaf = attachment_leaf(content_type, disposition, has_content_id);
    let sent_as_file = leaf.filename.is_some()
        || disposition
            .unwrap_or_default()
            .to_ascii_lowercase()
            .starts_with("attachment");
    if is_detached_signature(&lowered_content_type)
        && !(signature_files == SignatureFiles::Keep && sent_as_file)
    {
        return None;
    }
    if lowered_content_type.starts_with("text/calendar") {
        return None;
    }
    (disposition_type(disposition) == "attachment" || leaf.filename.is_some() || leaf.is_inline)
        .then_some(leaf)
}

fn is_pkcs7_mime(lowered_content_type: &str) -> bool {
    lowered_content_type.starts_with("application/pkcs7-mime")
        || lowered_content_type.starts_with("application/x-pkcs7-mime")
}

fn pkcs7_is_enveloped(content_type: &str, lowered_content_type: &str) -> bool {
    match extract_header_param(content_type, "smime-type").as_deref() {
        Some(kind) => kind.eq_ignore_ascii_case("enveloped-data"),
        None => lowered_content_type.contains("smime.p7m"),
    }
}

fn is_detached_signature(lowered_content_type: &str) -> bool {
    lowered_content_type.starts_with("application/pgp-signature")
        || lowered_content_type.starts_with("application/pkcs7-signature")
        || lowered_content_type.starts_with("application/x-pkcs7-signature")
}

/// Why a decrypted MIME tree cannot be shown completely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncompleteMime {
    /// Nested deeper than the parsers descend.
    NestingLimit,
    /// A multipart entity without a boundary, or without a single part.
    MalformedMultipart,
    /// `multipart/signed` that is not one content part and one signature, or
    /// that uses a protocol Satchel does not verify.
    MalformedSigned,
    /// An encrypted layer that would have to be shown in place.
    RemainingEncryption,
    /// Opaque signed-data below the root: its content would need unwrapping
    /// in place, and the reader would see a signature over text it never shows.
    UndecodedPart,
}

/// A part a decrypted entity shows, in document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShownLeaf {
    Text(String),
    /// As the part declares it. The decoder sanitizes it before display.
    Html(String),
}

/// A `multipart/signed` bundle, ready for verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetachedSignature {
    Smime(Vec<u8>),
    Pgp(Vec<u8>),
}

/// A decrypted MIME entity in which every part is accounted for: shown,
/// listed as an attachment, consumed as a signature or as one of several
/// alternatives, or refused with an [`IncompleteMime`].
#[derive(Debug, Default)]
pub struct CompleteMime {
    /// What the text view shows.
    pub text: Vec<ShownLeaf>,
    /// What the HTML view shows. It differs from `text` only where an
    /// alternative offers a plain and an HTML rendering.
    pub html: Vec<ShownLeaf>,
    pub attachments: Vec<RemoteAttachment>,
    /// Signatures over the whole entity, outermost first.
    pub root_signatures: Vec<DetachedSignature>,
    /// Opaque signed-data at the root. Its content is inside the signature,
    /// so nothing else has been decoded yet; the caller unwraps it.
    pub opaque_signed: Option<Vec<u8>>,
    /// Signatures below the root, each over some of what is shown.
    pub nested_signatures: Vec<DetachedSignature>,
}

/// Decode a decrypted entity, which has no second copy.
///
/// `parse_raw_message_body` is lenient on purpose: synced mail with one broken
/// part still shows the rest, and the server keeps the original. Here every
/// part reaches the reader or the whole entity is refused. Several text parts
/// are all shown, in order: Apple Mail writes an attachment placed mid-body as
/// text, file, text. Calendar and contact data, and parts without a name, are
/// listed as files.
pub fn decode_complete_mime(raw: &[u8]) -> Result<CompleteMime, IncompleteMime> {
    let (header, body) = split_header_and_body(raw);
    let mut counter = 0;
    let part = decode_mime_part(
        &MimePartHead::read(header),
        body,
        0,
        PartPlace::Root,
        &mut counter,
    )?;
    Ok(CompleteMime {
        text: part.text,
        html: part.html,
        attachments: part
            .attachments
            .into_iter()
            .map(|attachment| remote_attachment_from(attachment, EmbedPolicy::All))
            .collect(),
        root_signatures: part.root_signatures,
        opaque_signed: part.opaque_signed,
        nested_signatures: part.nested_signatures,
    })
}

struct MimePartHead {
    content_type: String,
    transfer_encoding: String,
    disposition: Option<String>,
    content_id: Option<String>,
}

impl MimePartHead {
    /// The same defaults `parse_body_part` applies to a part.
    fn read(header: &[u8]) -> Self {
        let header = String::from_utf8_lossy(header);
        Self {
            content_type: parse_header_value(&header, "Content-Type")
                .unwrap_or_else(|| "text/plain; charset=utf-8".to_string()),
            transfer_encoding: parse_header_value(&header, "Content-Transfer-Encoding")
                .unwrap_or_else(|| "8bit".to_string()),
            disposition: parse_header_value(&header, "Content-Disposition"),
            content_id: parse_header_value(&header, "Content-ID")
                .map(|value| value.trim_matches(['<', '>']).to_string())
                .filter(|value| !value.is_empty()),
        }
    }
}

/// Where a part sits, which decides what its leaves become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartPlace {
    /// The entity itself, or the content of a signature over it.
    Root,
    /// Shown in the body, below the root.
    Body,
    /// Inside a multipart the sender marked as an attachment: its leaves are
    /// files, as the attachment scan lists them for synced mail.
    Attached,
}

#[derive(Default)]
struct DecodedPart {
    text: Vec<ShownLeaf>,
    html: Vec<ShownLeaf>,
    attachments: Vec<ParsedAttachment>,
    root_signatures: Vec<DetachedSignature>,
    opaque_signed: Option<Vec<u8>>,
    nested_signatures: Vec<DetachedSignature>,
}

impl DecodedPart {
    fn shown(leaf: ShownLeaf) -> Self {
        Self {
            text: vec![leaf.clone()],
            html: vec![leaf],
            ..Default::default()
        }
    }

    fn shows_something(&self) -> bool {
        !self.text.is_empty() || !self.html.is_empty()
    }

    fn has_html(&self) -> bool {
        self.html
            .iter()
            .any(|leaf| matches!(leaf, ShownLeaf::Html(_)))
    }

    /// Everything but what it shows: files and signatures.
    fn take_files(&mut self, from: &mut DecodedPart) {
        self.attachments.append(&mut from.attachments);
        self.root_signatures.append(&mut from.root_signatures);
        self.nested_signatures.append(&mut from.nested_signatures);
    }

    fn append(&mut self, mut other: DecodedPart) {
        self.text.append(&mut other.text);
        self.html.append(&mut other.html);
        self.take_files(&mut other);
    }
}

fn decode_mime_part(
    head: &MimePartHead,
    body: &[u8],
    depth: usize,
    place: PartPlace,
    counter: &mut usize,
) -> Result<DecodedPart, IncompleteMime> {
    const MAX_DEPTH: usize = 10;
    if depth > MAX_DEPTH {
        return Err(IncompleteMime::NestingLimit);
    }
    let lowered = head.content_type.to_ascii_lowercase();
    let attached = disposition_type(head.disposition.as_deref()) == "attachment";

    if lowered.starts_with("multipart/") {
        let boundary = extract_header_param(&head.content_type, "boundary");
        if lowered.starts_with("multipart/encrypted") {
            return Err(IncompleteMime::RemainingEncryption);
        }
        if lowered.starts_with("multipart/signed") && place != PartPlace::Attached {
            let signed =
                split_signed(&head.content_type, body).ok_or(IncompleteMime::MalformedSigned)?;
            let (header, content) = signed_mime::entity_header_and_body(signed.entity);
            // A signature over the root covers what its content shows.
            let content_place = if place == PartPlace::Root {
                PartPlace::Root
            } else {
                PartPlace::Body
            };
            let mut part = decode_mime_part(
                &MimePartHead::read(header),
                content,
                depth + 1,
                content_place,
                counter,
            )?;
            let signature = verifier_bundle(&signed)?;
            if place == PartPlace::Root {
                part.root_signatures.insert(0, signature);
            } else {
                part.nested_signatures.insert(0, signature);
            }
            return Ok(part);
        }
        let sections = boundary
            .map(|boundary| split_multipart_sections(body, &boundary))
            .unwrap_or_default();
        if sections.is_empty() {
            return Err(IncompleteMime::MalformedMultipart);
        }
        let child_place = if place == PartPlace::Attached || (depth > 0 && attached) {
            PartPlace::Attached
        } else {
            PartPlace::Body
        };
        let mut children = Vec::with_capacity(sections.len());
        for section in sections {
            let (header, content) = split_header_and_body(section);
            children.push(decode_mime_part(
                &MimePartHead::read(header),
                content,
                depth + 1,
                child_place,
                counter,
            ));
        }
        if child_place != PartPlace::Attached && lowered.starts_with("multipart/alternative") {
            return choose_alternative(children);
        }
        let mut part = DecodedPart::default();
        for child in children {
            part.append(child?);
        }
        return Ok(part);
    }

    if is_pkcs7_mime(&lowered) {
        if (depth > 0 && attached) || place == PartPlace::Attached {
            // A file, such as a forwarded encrypted mail.
            return Ok(attachment_part(head, body, counter));
        }
        if pkcs7_is_enveloped(&head.content_type, &lowered) {
            return Err(IncompleteMime::RemainingEncryption);
        }
        if place != PartPlace::Root {
            return Err(IncompleteMime::UndecodedPart);
        }
        return Ok(DecodedPart {
            opaque_signed: Some(decode_part_bytes(body, &head.transfer_encoding)),
            ..Default::default()
        });
    }

    if lowered.starts_with("message/rfc822") {
        if place == PartPlace::Attached
            || attached_message_filename(&head.content_type, head.disposition.as_deref()).is_some()
        {
            return Ok(attachment_part(head, body, counter));
        }
        let decoded = decode_part_bytes(body, &head.transfer_encoding);
        let (header, embedded) = split_header_and_body(&decoded);
        // The attachment scan judges the embedded root by the outer part.
        let embedded_head = MimePartHead {
            disposition: head.disposition.clone(),
            content_id: head.content_id.clone(),
            ..MimePartHead::read(header)
        };
        return decode_mime_part(
            &embedded_head,
            embedded,
            depth + 1,
            PartPlace::Body,
            counter,
        );
    }

    if place != PartPlace::Attached
        && !attached
        && lowered.starts_with("text/")
        && default_file_name(&lowered).is_none()
    {
        let text = normalize_body_text(&decode_part_content(
            body,
            &head.transfer_encoding,
            &head.content_type,
        ));
        let mut part = if text.is_empty() {
            DecodedPart::default()
        } else if lowered.starts_with("text/html") {
            DecodedPart::shown(ShownLeaf::Html(text))
        } else {
            DecodedPart::shown(ShownLeaf::Text(text))
        };
        // A named text part is a file too, as the attachment scan lists it.
        let leaf = attachment_leaf(
            &head.content_type,
            head.disposition.as_deref(),
            head.content_id.is_some(),
        );
        if leaf.filename.is_some() {
            part.attachments
                .extend(attachment_part(head, body, counter).attachments);
        }
        return Ok(part);
    }

    Ok(attachment_part(head, body, counter))
}

/// The two parts of a `multipart/signed` entity, byte for byte, as
/// `signed_mime` splits them for display and verification of synced mail.
/// `None` for anything it refuses, and for an entity with nothing in it.
fn split_signed<'a>(content_type: &str, body: &'a [u8]) -> Option<signed_mime::SignedParts<'a>> {
    signed_mime::split(content_type, body)
        .ok()
        .filter(|parts| !parts.entity.trim_ascii().is_empty())
}

/// The bundle the verifier splits again, built so that it can only find the
/// entity the decoder shows.
///
/// Verifiers read `multipart/signed` with parsers of their own. Handed the
/// original body, one that took a delimiter or boundary differently from the
/// decoder would check a signature over parts the reader never sees. Here the
/// boundary is derived from both parts and occurs in neither, so every reading
/// agrees.
fn verifier_bundle(
    signed: &signed_mime::SignedParts<'_>,
) -> Result<DetachedSignature, IncompleteMime> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(signed.entity)
        .chain_update([0u8])
        .chain_update(signed.signature)
        .finalize();
    let boundary = format!(
        "=_satchel_signed_{}",
        digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    if [signed.entity, signed.signature]
        .iter()
        .any(|part| find_bytes(part, boundary.as_bytes()).is_some())
    {
        return Err(IncompleteMime::MalformedSigned);
    }
    let protocol = match signed.protocol {
        SignedProtocol::OpenPgp => "application/pgp-signature",
        SignedProtocol::Smime => "application/pkcs7-signature",
    };
    let mut bundle = format!(
        "Content-Type: multipart/signed; boundary=\"{boundary}\"; protocol=\"{protocol}\"\r\n\r\n--{boundary}\r\n"
    )
    .into_bytes();
    bundle.extend_from_slice(signed.entity);
    bundle.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
    bundle.extend_from_slice(signed.signature);
    bundle.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    // Both verifiers split the bundle with `signed_mime` again; it must find
    // the same entity.
    if signed_mime::split_bundle(&bundle).map(|parts| parts.entity) != Ok(signed.entity) {
        return Err(IncompleteMime::MalformedSigned);
    }
    Ok(match signed.protocol {
        SignedProtocol::OpenPgp => DetachedSignature::Pgp(bundle),
        SignedProtocol::Smime => DetachedSignature::Smime(bundle),
    })
}

/// One rendering per view. Files are never renderings: an invitation offered
/// as an alternative, or a file inside one that is not shown, stays listed.
/// A signature counts only where its content is shown.
///
/// RFC 2046 orders alternatives by fidelity, so the last one with HTML is the
/// HTML view. The text view prefers a rendering without HTML.
fn choose_alternative(
    children: Vec<Result<DecodedPart, IncompleteMime>>,
) -> Result<DecodedPart, IncompleteMime> {
    let mut decoded = Vec::with_capacity(children.len());
    for child in children {
        match child {
            Ok(part) => decoded.push(part),
            // The reader shows an alternative it can render instead.
            Err(IncompleteMime::UndecodedPart) => {}
            Err(error) => return Err(error),
        }
    }
    if decoded.is_empty() {
        return Err(IncompleteMime::UndecodedPart);
    }
    let html_view = decoded.iter().rposition(DecodedPart::has_html);
    let text_view = decoded
        .iter()
        .position(|part| part.shows_something() && !part.has_html())
        .or(html_view)
        .or_else(|| decoded.iter().position(DecodedPart::shows_something));
    let html_view = html_view.or(text_view);
    let mut chosen = DecodedPart::default();
    for (index, mut part) in decoded.into_iter().enumerate() {
        let for_text = Some(index) == text_view;
        let for_html = Some(index) == html_view;
        chosen.attachments.append(&mut part.attachments);
        if part.shows_something() && !for_text && !for_html {
            // Consumed as an alternative rendering of the same content.
            continue;
        }
        if for_text {
            chosen.text.append(&mut part.text);
        }
        if for_html {
            chosen.html.append(&mut part.html);
        }
        chosen.take_files(&mut part);
    }
    Ok(chosen)
}

/// The name a file gets when its part has none and its type is data the
/// reader does not show as text.
fn default_file_name(lowered_content_type: &str) -> Option<&'static str> {
    if lowered_content_type.starts_with("text/calendar") {
        Some("invite.ics")
    } else if ["text/vcard", "text/x-vcard", "text/directory"]
        .iter()
        .any(|kind| lowered_content_type.starts_with(kind))
    {
        Some("contact.vcf")
    } else if lowered_content_type.starts_with("message/rfc822") {
        Some("attached-message.eml")
    } else {
        None
    }
}

/// A leaf kept as a file, named or not. TNEF expands as in the attachment scan.
fn attachment_part(head: &MimePartHead, body: &[u8], counter: &mut usize) -> DecodedPart {
    let lowered = head.content_type.to_ascii_lowercase();
    let LeafAttachment {
        filename,
        is_inline,
    } = attachment_leaf(
        &head.content_type,
        head.disposition.as_deref(),
        head.content_id.is_some(),
    );
    let filename = filename.or_else(|| default_file_name(&lowered).map(str::to_string));
    let bytes = decode_part_bytes(body, &head.transfer_encoding);
    if is_tnef_part(&lowered, filename.as_deref()) {
        let expanded = expand_tnef_attachments(&bytes, counter);
        if !expanded.is_empty() {
            return DecodedPart {
                attachments: expanded,
                ..Default::default()
            };
        }
    }
    let message = lowered.starts_with("message/rfc822");
    *counter += 1;
    DecodedPart {
        attachments: vec![ParsedAttachment {
            remote_part_id: format!("mime-{counter}"),
            filename,
            content_type: crate::email::mime_type::normalize_mime_type(&head.content_type),
            content_id: head.content_id.clone(),
            is_inline: is_inline && !message,
            bytes,
        }],
        ..Default::default()
    }
}

/// The attachments of one body part of a multipart at `depth`.
fn collect_section_attachments(
    part_header: &[u8],
    part_body: &[u8],
    depth: usize,
    signature_files: SignatureFiles,
    counter: &mut usize,
    out: &mut Vec<ParsedAttachment>,
) {
    let part_header = String::from_utf8_lossy(part_header);
    let part_type = parse_header_value(&part_header, "Content-Type")
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let part_disposition = parse_header_value(&part_header, "Content-Disposition");
    let part_encoding = parse_header_value(&part_header, "Content-Transfer-Encoding")
        .unwrap_or_else(|| "8bit".to_string());
    let part_content_id = parse_header_value(&part_header, "Content-ID")
        .map(|value| value.trim_matches(['<', '>']).to_string())
        .filter(|value| !value.is_empty());
    collect_attachment_parts(
        &part_type,
        &part_encoding,
        part_body,
        part_disposition.as_deref(),
        part_content_id,
        depth + 1,
        signature_files,
        counter,
        out,
    );
}

fn is_tnef_part(lowered_content_type: &str, filename: Option<&str>) -> bool {
    lowered_content_type.starts_with("application/ms-tnef")
        || lowered_content_type.starts_with("application/vnd.ms-tnef")
        || filename.is_some_and(|value| value.eq_ignore_ascii_case("winmail.dat"))
}

fn expand_tnef_attachments(bytes: &[u8], counter: &mut usize) -> Vec<ParsedAttachment> {
    let Ok(attachments) = tnef::read_attachments(bytes) else {
        return Vec::new();
    };
    attachments
        .into_iter()
        .filter(|attachment| !attachment.data.is_empty())
        .map(|attachment| {
            *counter += 1;
            let filename = attachment
                .transport_filename
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    if attachment.title.trim().is_empty() {
                        None
                    } else {
                        Some(attachment.title)
                    }
                });
            ParsedAttachment {
                remote_part_id: format!("mime-{counter}"),
                filename,
                content_type: "application/octet-stream".to_string(),
                content_id: None,
                is_inline: false,
                bytes: attachment.data.to_vec(),
            }
        })
        .collect()
}

/// `[T]::split` only splits on a single element, and a MIME boundary is a
/// whole string.
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    memchr::memmem::find(haystack, needle)
}

/// The offset just past the end of a delimiter line.
///
/// `None` means the line carries something besides trailing whitespace — then
/// the match belongs to a longer boundary that merely starts like this one.
fn delimiter_line_end(body: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while matches!(body.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    match body.get(index) {
        None => Some(body.len()),
        Some(b'\n') => Some(index + 1),
        Some(b'\r') if body.get(index + 1) == Some(&b'\n') => Some(index + 2),
        _ => None,
    }
}

/// Split a multipart body into its parts.
///
/// A delimiter is a line of its own (RFC 2046): the body's very first line, or
/// one introduced by a newline. Matching `--boundary` at any byte position let
/// an outer boundary that is a prefix of an inner one — `=_b_1` against
/// `=_b_12` — cut the inner parts apart, and their remains were stored as the
/// message text. A part whose own content begins with `--` no longer ends the
/// walk either; only the real closing delimiter does.
fn split_multipart_sections<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let marker = format!("--{boundary}").into_bytes();
    if marker.len() > body.len() {
        return Vec::new();
    }

    let mut sections = Vec::new();
    let mut part_start: Option<usize> = None;
    for index in memchr::memmem::find_iter(body, &marker) {
        if index != 0 && body.get(index.wrapping_sub(1)) != Some(&b'\n') {
            continue;
        }
        let after = index + marker.len();
        let closing = body[after..].starts_with(b"--");
        let Some(next_line) = delimiter_line_end(body, if closing { after + 2 } else { after })
        else {
            continue;
        };

        if let Some(start) = part_start.take() {
            // The newline that introduced this delimiter belongs to the
            // delimiter, not to the part before it.
            let mut end = index;
            if end > start && body[end - 1] == b'\n' {
                end -= 1;
            }
            if end > start && body[end - 1] == b'\r' {
                end -= 1;
            }
            let part = body[start..end].trim_ascii();
            if !part.is_empty() {
                sections.push(part);
            }
        }
        if closing {
            return sections;
        }
        part_start = Some(next_line);
    }

    // No closing delimiter: keep what the sender did write.
    if let Some(start) = part_start {
        let part = body[start..].trim_ascii();
        if !part.is_empty() {
            sections.push(part);
        }
    }
    sections
}

fn detect_leading_multipart_boundary(body: &[u8]) -> Option<String> {
    let first = body
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|line| !line.is_empty())?;
    // A boundary is `bcharsnospace` per RFC 2046, so anything unreadable as
    // UTF-8 here is not one.
    let first = std::str::from_utf8(first).ok()?;
    let boundary = first.strip_prefix("--")?;
    if boundary.is_empty()
        || boundary.starts_with("--")
        || boundary.len() > 180
        || boundary.chars().any(char::is_whitespace)
    {
        return None;
    }

    let first_part = split_multipart_sections(body, boundary)
        .into_iter()
        .next()?;
    let (part_header, _) = split_header_and_body(first_part);
    parse_header_value(&String::from_utf8_lossy(part_header), "Content-Type")?;

    Some(boundary.to_string())
}

fn split_header_and_body(section: &[u8]) -> (&[u8], &[u8]) {
    if let Some(index) = find_bytes(section, b"\r\n\r\n") {
        return (&section[..index], &section[index + 4..]);
    }
    if let Some(index) = find_bytes(section, b"\n\n") {
        return (&section[..index], &section[index + 2..]);
    }
    (b"", section)
}

pub(crate) fn extract_header_param(input: &str, key: &str) -> Option<String> {
    let needle = key.to_ascii_lowercase();
    for raw_part in input.split(';').skip(1) {
        // An empty or valueless segment is not the end of the header. Bounce
        // generators write `multipart/mixed; ; boundary="x"`, and giving up
        // there cost the message its body and every attachment.
        let Some((name, value)) = raw_part.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(&needle) {
            let trimmed = value.trim().trim_matches('"').trim_matches('\'').trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_filename_param(input: &str) -> Option<String> {
    extract_rfc2231_param(input, "filename").or_else(|| extract_rfc2231_param(input, "name"))
}

fn extract_rfc2231_param(input: &str, key: &str) -> Option<String> {
    let key_lc = key.to_ascii_lowercase();
    let mut plain = None::<String>;
    let mut extended = None::<String>;
    let mut segments = Vec::<(usize, bool, String)>::new();

    for raw_part in input.split(';').skip(1) {
        let Some((name_raw, value_raw)) = raw_part.split_once('=') else {
            continue;
        };
        let name = name_raw.trim().to_ascii_lowercase();
        let value = value_raw
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        if name == key_lc {
            plain = Some(value);
            continue;
        }
        if name == format!("{key_lc}*") {
            extended = Some(value);
            continue;
        }
        if let Some(rest) = name.strip_prefix(&(key_lc.clone() + "*")) {
            let extended_segment = rest.ends_with('*');
            let index_raw = rest.trim_end_matches('*');
            if let Ok(index) = index_raw.parse::<usize>() {
                segments.push((index, extended_segment, value));
            }
        }
    }

    if let Some(value) = decode_rfc2231_segments(&segments) {
        return Some(value);
    }
    if let Some(value) = extended {
        return Some(decode_rfc2231_value(&value));
    }
    plain.map(|value| decode_mime_encoded_words(&value))
}

fn decode_part_content(raw: &[u8], transfer_encoding: &str, content_type: &str) -> String {
    let decoded_bytes = decode_part_bytes(raw, transfer_encoding);

    let charset = extract_header_param(content_type, "charset")
        .unwrap_or_else(|| "utf-8".to_string())
        .to_ascii_lowercase();
    decode_bytes_with_charset(&decoded_bytes, &charset)
}

/// Base64 as senders actually emit it: padding optional, non-zero bits in the
/// last quantum tolerated. The canonical engine rejected both, and the
/// rejection used to become an empty body or a zero-byte attachment.
const LENIENT_BASE64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// Undoes only the transfer encoding. The result is still in the part's own
/// charset — `decode_part_content` is what turns it into text.
fn decode_part_bytes(raw: &[u8], transfer_encoding: &str) -> Vec<u8> {
    match transfer_encoding.trim().to_ascii_lowercase().as_str() {
        "base64" => {
            let compact = raw
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect::<Vec<u8>>();
            match LENIENT_BASE64.decode(&compact) {
                Ok(decoded) => decoded,
                Err(error) => decode_base64_prefix(&compact, &error),
            }
        }
        "quoted-printable" => decode_quoted_printable_bytes(raw),
        _ => raw.to_vec(),
    }
}

/// Keep the longest decodable prefix of a base64 part.
///
/// Whatever the sender broke sits at one offset; everything before it is real
/// content. Returning nothing is the one answer that is certainly wrong.
///
/// The cut is the earlier of the first byte outside the alphabet and the
/// offset the decoder named — the decoder reports the end of the chunk it
/// choked on, which is further along than the byte that spoiled it.
fn decode_base64_prefix(compact: &[u8], error: &base64::DecodeError) -> Vec<u8> {
    let reported = match *error {
        base64::DecodeError::InvalidByte(offset, _)
        | base64::DecodeError::InvalidLastSymbol { offset, .. }
        | base64::DecodeError::InvalidLength(offset) => offset,
        base64::DecodeError::InvalidPadding => compact.len(),
    };
    let first_foreign = compact
        .iter()
        .position(
            |byte| !matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'='),
        )
        .unwrap_or(compact.len());
    let cut = reported.min(first_foreign).min(compact.len());
    // A single leftover symbol carries no whole byte.
    let usable = if cut % 4 == 1 { cut - 1 } else { cut };
    let decoded = LENIENT_BASE64
        .decode(&compact[..usable])
        .or_else(|_| LENIENT_BASE64.decode(&compact[..usable / 4 * 4]))
        .unwrap_or_default();
    tracing::warn!(
        cut = usable,
        encoded = compact.len(),
        decoded = decoded.len(),
        "base64 part did not decode in full: {error}"
    );
    decoded
}

fn normalize_body_text(input: &str) -> String {
    let mut text = input.replace("\r\n", "\n").replace('\r', "\n");
    text = text.replace('\0', "");

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    trimmed.to_string()
}

/// Bodies stored by versions with the old MIME normaliser can be recognised
/// without guessing from their markup: the parser cut the decoded part at this
/// exact byte boundary. Keep the cached prefix until a replacement fetch has
/// succeeded, but do not mistake it for a complete body.
pub fn is_legacy_truncated_body(body: Option<&str>) -> bool {
    // The old truncation stepped back to the preceding character boundary, so a
    // multibyte character at the cutoff can leave up to three bytes fewer.
    body.is_some_and(|content| (64 * 1024 - 3..=64 * 1024).contains(&content.len()))
}

pub fn build_snippet(subject: &str, body_text: Option<&str>, body_html: Option<&str>) -> String {
    // The snippet feeds the thread list and the new-mail notification, whose
    // body renders as `subject\nsnippet`. Stopping at the first line break
    // would show nothing but the salutation ("Hallo zusammen,") for the plain
    // mails people actually write, so whitespace — including newlines —
    // collapses and the snippet runs on into the real content.
    const MAX_SNIPPET: usize = 220;

    let snippet_from = |text: &str| -> Option<String> {
        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            return None;
        }
        let mut snippet: String = collapsed.chars().take(MAX_SNIPPET).collect();
        if collapsed.chars().count() > MAX_SNIPPET {
            snippet.push('…');
        }
        Some(snippet)
    };

    if let Some(body) = body_text {
        if let Some(snippet) = snippet_from(&crate::email::preview::preview_body(body)) {
            return snippet;
        }
    }

    if let Some(html) = body_html {
        if let Some(snippet) = snippet_from(&crate::email::preview::preview_body(
            &html_snippet_text(html),
        )) {
            return snippet;
        }
    }

    subject.trim().to_string()
}

fn html_snippet_text(html: &str) -> String {
    // Stripping only the tags leaves the contents of non-visible elements such
    // as <style>, <script> and <title> behind. That CSS then becomes the stored
    // snippet and, for new mail, the native notification preview. Ammonia's
    // default clean-content set removes style/script contents; title is added
    // explicitly because a document title is not part of the message body.
    let visible_html = ammonia::Builder::default()
        .add_clean_content_tags(&["title"])
        .clean(html)
        .to_string();
    // Line breaks the markup draws, so the preview can find where the
    // signature starts. Ammonia has already normalised the tag spelling.
    let mut lined = visible_html;
    for tag in [
        "<br>", "</p>", "</div>", "</li>", "</tr>", "</h1>", "</h2>", "</h3>",
    ] {
        lined = lined.replace(tag, &format!("{tag}\n"));
    }
    crate::email::text::strip_html_tags(&lined.replace("&nbsp;", " "))
}

/// How far ahead of the ingest a `Date` header may point before it stops
/// counting as evidence.
///
/// Clock skew of a few hours is ordinary. A year is not: an unclamped future
/// date pins its thread to the top of every list and, through the
/// `last_message_date >= …` guard of the thread projection, blocks every later
/// message from updating that thread's subject and snippet.
const FUTURE_DATE_TOLERANCE: chrono::TimeDelta = chrono::TimeDelta::hours(24);

/// The date a message is filed under.
///
/// `server_timestamp` is the provider's own receive time — IMAP INTERNALDATE;
/// POP3 and file imports have none. Without a readable `Date` header and
/// without it the epoch is used: the only substitute that is identical on
/// every refetch and never sorts a message above mail that really is new.
/// Beyond the tolerance the header says nothing, and `now` — when this run saw
/// the message — is what is left.
pub fn parse_message_date(
    header: &str,
    server_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let from_header = parse_header_value(header, "Date").and_then(|raw| {
        let cleaned = strip_parenthesized_comments(raw.trim());
        chrono::DateTime::parse_from_rfc2822(&cleaned)
            .or_else(|_| chrono::DateTime::parse_from_rfc2822(raw.trim()))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(&cleaned))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(raw.trim()))
            .ok()
            .map(|value| value.with_timezone(&chrono::Utc))
    });

    let resolved = from_header
        .or(server_timestamp)
        .unwrap_or(chrono::DateTime::UNIX_EPOCH);
    let filed = if resolved > now + FUTURE_DATE_TOLERANCE {
        now
    } else {
        resolved
    };
    filed.to_rfc3339()
}

/// Whether the second MIME parser could add anything to the first one's result.
///
/// The fallback re-parses the whole message, and `merge_extracted_imap_fallback`
/// only ever fills a gap: a missing text or HTML body (not on a root crypto
/// part) or an empty attachment list (not on a signed root). Without a gap its
/// result would be thrown away.
fn extracted_fallback_could_help(parsed: &ParsedBody) -> bool {
    (parsed.attachments.is_empty() && !parsed.trust.signed_binding)
        || (!parsed.trust.root_crypto && (parsed.text.is_none() || parsed.html.is_none()))
}

/// What a mailbox says about Satchel's keywords, for the account verdict.
/// RFC 7162 3.2.3: a server with QRESYNC supports CONDSTORE, advertised or not.
fn tracks_modseq(condstore: bool, qresync: bool) -> bool {
    condstore || qresync
}

/// A QRESYNC read as a snapshot: changed flags plus the vanished UIDs.
fn qresync_snapshot(read: QresyncRead, gmail_free: bool, known: FlagBaseline) -> FlagSnapshot {
    let flags: Vec<Flag<'_>> = read
        .permanent_flags
        .iter()
        .map(|flag| Flag::from(flag.as_str()))
        .collect();
    let mut changed: Vec<u32> = read.changed.keys().copied().collect();
    changed.sort_unstable();
    FlagSnapshot {
        snapshot: crate::providers::traits::RemoteMessageStateSnapshot {
            states: changed
                .iter()
                .map(|uid| state_from_flags(*uid, read.changed.get(uid)))
                .collect(),
            remote_uidvalidity: Some(known.uidvalidity),
            custom_keywords: Some(keyword_support(gmail_free, &flags)),
        },
        // A reset counter would show as a lower value: keep the baseline then.
        highest_modseq: read.highest_modseq.filter(|value| *value >= known.modseq),
        incremental: true,
        vanished: Some(crate::sync::folder_reconcile::normalize_uid_ranges(
            read.vanished,
        )),
    }
}

fn keyword_support(
    gmail_free: bool,
    permanent_flags: &[async_imap::types::Flag<'_>],
) -> crate::providers::traits::KeywordSupport {
    use crate::providers::traits::KeywordSupport;
    if !gmail_free {
        KeywordSupport::GmailHost
    } else if allows_custom_keywords(permanent_flags) {
        KeywordSupport::Allowed
    } else {
        KeywordSupport::NotAllowed
    }
}

/// Gmail's IMAP hosts. Keywords there become Gmail labels with Gmail's own
/// semantics, so markers are not written over IMAP to them.
pub(crate) fn is_gmail_imap_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    host == "imap.gmail.com" || host == "imap.googlemail.com" || host.ends_with(".googlemail.com")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelfFilingFamily {
    Gmail,
    Microsoft365,
}

fn bare_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// SMTP hosts that save every accepted submission to Sent themselves: Gmail
/// does so unconditionally, Exchange Online by default for SMTP AUTH.
fn smtp_family(host: &str) -> Option<SelfFilingFamily> {
    match bare_host(host).as_str() {
        "smtp.gmail.com" | "smtp.googlemail.com" => Some(SelfFilingFamily::Gmail),
        "smtp.office365.com" | "smtp-mail.outlook.com" => Some(SelfFilingFamily::Microsoft365),
        _ => None,
    }
}

fn imap_family(host: &str) -> Option<SelfFilingFamily> {
    if is_gmail_imap_host(host) {
        return Some(SelfFilingFamily::Gmail);
    }
    match bare_host(host).as_str() {
        "outlook.office365.com" | "imap-mail.outlook.com" => Some(SelfFilingFamily::Microsoft365),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn smtp_host_files_sent_copy(host: &str) -> bool {
    smtp_family(host).is_some()
}

/// Whether our own Sent APPEND would duplicate the server's copy.
///
/// Automatic only when the submission and the mailbox belong to the same
/// self-filing provider and the SMTP login is the IMAP account itself: a relay
/// or another mailbox's login leaves this mailbox without any copy.
pub(crate) fn submission_files_sent_copy(
    mode: SentCopyMode,
    smtp_host: &str,
    smtp_username: &str,
    imap_host: &str,
    imap_username: &str,
) -> bool {
    match mode {
        SentCopyMode::Skip => true,
        SentCopyMode::Append => false,
        SentCopyMode::Auto => {
            let family = smtp_family(smtp_host);
            family.is_some()
                && family == imap_family(imap_host)
                && smtp_username
                    .trim()
                    .eq_ignore_ascii_case(imap_username.trim())
        }
    }
}

/// What a lookup of the copy in the Sent folder found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SentLookup {
    /// The folder was searched, or does not exist: the copy is not there.
    Absent,
    /// A message with this identity is already filed.
    Present,
    /// The server did not answer the question.
    Unknown(String),
}

/// What filing a Sent copy needs from the server.
#[async_trait::async_trait]
trait SentFolderOps: Send {
    /// Whether `folder` holds this very message.
    async fn lookup(&mut self, folder: &str, raw: &[u8], message_id: &str) -> SentLookup;
    async fn append(&mut self, folder: &str, raw: &[u8]) -> Result<(), String>;
}

/// File the copy. `retry` says an earlier attempt may have reached the server:
/// only then is the folder searched, because on a first attempt a hit would be
/// someone else's message. A lookup that cannot settle the question stops the
/// job for recovery instead of guessing between a duplicate and a lost copy.
async fn file_sent_copy(
    ops: &mut dyn SentFolderOps,
    folder: &str,
    raw: &[u8],
    retry: bool,
) -> crate::sync::errors::SyncResult<()> {
    if retry {
        let Some(id) = raw_message_id(raw) else {
            return Err(SyncError::Permanent(
                crate::sync::errors::SENT_COPY_UNVERIFIED.into(),
            ));
        };
        match ops.lookup(folder, raw, &id).await {
            SentLookup::Present => return Ok(()),
            SentLookup::Absent => {}
            SentLookup::Unknown(reason) => {
                tracing::warn!("sent copy lookup inconclusive: {reason}");
                return Err(SyncError::Transient(
                    crate::sync::errors::SENT_COPY_UNVERIFIED.into(),
                ));
            }
        }
    }
    ops.append(folder, raw).await.map_err(Into::into)
}

/// What a stored header says about whether it is our copy.
#[derive(Debug, PartialEq, Eq)]
enum Evidence {
    Match,
    Mismatch,
    /// A header we carry is missing from the stored one and none disagrees.
    Insufficient,
}

/// Judge every SEARCH hit. A confirmed match wins; otherwise any hit that
/// could not be judged (no header, or one without `Date`/`From`) leaves the
/// question open, so only definite mismatches mean the copy is absent.
fn judge_sent_candidates(raw: &[u8], uids: &[u32], entries: &[SyncFetch]) -> SentLookup {
    let mut open = None;
    for uid in uids {
        let header = entries
            .iter()
            .find(|entry| entry.uid == Some(*uid))
            .and_then(SyncFetch::header);
        let Some(header) = header else {
            open.get_or_insert_with(|| format!("no header for UID {uid}"));
            continue;
        };
        match sent_evidence(raw, &String::from_utf8_lossy(header)) {
            Evidence::Match => return SentLookup::Present,
            Evidence::Mismatch => {}
            Evidence::Insufficient => {
                open.get_or_insert_with(|| format!("incomplete header for UID {uid}"));
            }
        }
    }
    match open {
        Some(reason) => SentLookup::Unknown(reason),
        None => SentLookup::Absent,
    }
}

/// Header values that must agree for a stored message to be our copy.
fn sent_evidence(ours: &[u8], stored_header: &str) -> Evidence {
    let head_end = ours
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(ours.len());
    let ours = String::from_utf8_lossy(&ours[..head_end]).into_owned();
    let mut evidence = Evidence::Match;
    for name in ["Message-ID", "Date", "From"] {
        let Some(ours) = parse_raw_header_value(&ours, name) else {
            continue;
        };
        match parse_raw_header_value(stored_header, name) {
            None => evidence = Evidence::Insufficient,
            Some(theirs) if theirs.trim().is_empty() => evidence = Evidence::Insufficient,
            Some(theirs) if !theirs.trim().eq_ignore_ascii_case(ours.trim()) => {
                return Evidence::Mismatch;
            }
            Some(_) => {}
        }
    }
    evidence
}

/// The `Message-ID` of a raw message, from the header block only.
fn raw_message_id(raw: &[u8]) -> Option<String> {
    let head_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut lines = head.split("\r\n").peekable();
    while let Some(line) = lines.next() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !name.eq_ignore_ascii_case("message-id") {
            continue;
        }
        let mut value = value.trim().to_string();
        while let Some(next) = lines.peek().filter(|next| next.starts_with([' ', '\t'])) {
            value.push_str(next.trim());
            lines.next();
        }
        return (value.starts_with('<') && value.ends_with('>')).then_some(value);
    }
    None
}

struct ImapSentOps<'a, T>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    session: &'a mut async_imap::Session<T>,
    append_timeout: Duration,
}

#[async_trait::async_trait]
impl<T> SentFolderOps for ImapSentOps<'_, T>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    async fn lookup(&mut self, folder: &str, raw: &[u8], message_id: &str) -> SentLookup {
        match timeout(ImapProvider::op_timeout(), self.session.select(folder)).await {
            Ok(Ok(_)) => {}
            // A folder that is not there cannot hold the copy.
            Ok(Err(async_imap::error::Error::No(reason)))
                if is_missing_mailbox_response(&reason) =>
            {
                return SentLookup::Absent;
            }
            Ok(Err(error)) => return SentLookup::Unknown(format!("SELECT {folder}: {error}")),
            Err(_) => return SentLookup::Unknown(format!("SELECT {folder} timed out")),
        }
        let uids = match ImapProvider::find_draft_uids(self.session, message_id).await {
            Ok(uids) => uids,
            Err(error) => return SentLookup::Unknown(format!("SEARCH: {error}")),
        };
        if uids.is_empty() {
            return SentLookup::Absent;
        }
        let mut uids = uids.into_iter().collect::<Vec<_>>();
        uids.sort_unstable();
        let set = uids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        // The tagged status counts: a refused FETCH proves nothing.
        let fetched = timeout(
            ImapProvider::op_timeout(),
            checked_fetch(
                self.session,
                &format!("UID FETCH {set} (BODY.PEEK[HEADER])"),
            ),
        )
        .await;
        let entries = match fetched {
            Ok(Ok(entries)) => entries,
            Ok(Err(error)) => return SentLookup::Unknown(format!("FETCH sent copy: {error}")),
            Err(_) => return SentLookup::Unknown("FETCH sent copy timed out".into()),
        };
        judge_sent_candidates(raw, &uids, &entries)
    }

    async fn append(&mut self, folder: &str, raw: &[u8]) -> Result<(), String> {
        let session = &mut *self.session;
        let first = timeout(
            self.append_timeout,
            session.append(folder, Some("(\\Seen)"), None, raw),
        )
        .await
        .map_err(|_| format!("imap APPEND {folder} timed out"))?
        .map_err(|err| format!("imap APPEND {folder} failed: {err}"));
        let Err(err) = first else {
            return Ok(());
        };
        // RFC 3501 §6.3.11: TRYCREATE says the mailbox is missing and a
        // CREATE would help. Once, not in a loop — a server that keeps
        // answering TRYCREATE after a successful CREATE is not fixed by a
        // second round.
        if !is_trycreate_response(&err) {
            return Err(err);
        }
        timeout(ImapProvider::op_timeout(), session.create(folder))
            .await
            .map_err(|_| format!("imap CREATE {folder} timed out"))?
            .map_err(|create_err| format!("imap CREATE {folder} failed: {create_err}"))?;
        timeout(
            self.append_timeout,
            session.append(folder, Some("(\\Seen)"), None, raw),
        )
        .await
        .map_err(|_| format!("imap APPEND {folder} timed out"))?
        .map_err(|err| format!("imap APPEND {folder} failed: {err}"))
    }
}

/// One copy in a folder's marker write.
#[derive(Debug, Clone)]
struct MarkerCopyRef {
    target: usize,
    uid: u32,
    expected: Option<crate::providers::traits::WorkflowMarker>,
}

#[derive(Debug, Clone)]
struct MarkerFolderWrite {
    uidvalidity: u32,
    copies: Vec<MarkerCopyRef>,
}

/// Group every target's copies by folder. A copy without a usable UID or
/// generation is left out: best effort, never a reason to fail the row.
fn plan_marker_writes(
    targets: &[crate::providers::traits::MarkerTarget],
) -> std::collections::BTreeMap<String, MarkerFolderWrite> {
    let mut plan = std::collections::BTreeMap::<String, MarkerFolderWrite>::new();
    for (index, target) in targets.iter().enumerate() {
        for reference in &target.refs {
            let Some(folder) = reference
                .source_folder
                .as_deref()
                .map(str::trim)
                .filter(|folder| !folder.is_empty())
            else {
                continue;
            };
            let (Some(uid), Some(uidvalidity)) = (
                reference
                    .remote_id
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|uid| *uid > 0),
                reference.source_uidvalidity.filter(|value| *value != 0),
            ) else {
                continue;
            };
            let entry = plan
                .entry(folder.to_string())
                .or_insert_with(|| MarkerFolderWrite {
                    uidvalidity,
                    copies: Vec::new(),
                });
            // Copies of another generation of the same folder cannot be
            // addressed in this SELECT; they are stale refs anyway.
            if entry.uidvalidity == uidvalidity {
                entry.copies.push(MarkerCopyRef {
                    target: index,
                    uid,
                    expected: target.expected,
                });
            }
        }
    }
    plan
}

/// What one folder did with its copies.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MarkerFolderOutcome {
    /// A definite `NO`/`BAD` on the keyword STORE. In INBOX this turns the
    /// account local-only for a while.
    Refused,
    /// Not written this time, and no verdict on the account: a SELECT the
    /// server refused, a busy mailbox (`[UNAVAILABLE]`, `[INUSE]`, …), a
    /// changed UIDVALIDITY, no `\*` in this session. The snapshot decides
    /// about `\*`; the row settles either way.
    Unavailable,
    /// Written; these targets had a copy whose marker was not the expected
    /// one and was left alone.
    Written { skipped: Vec<usize> },
    /// A later chunk was refused (`refused`) or the server was busy. The
    /// `written` targets have every copy in this folder done; the others
    /// were not, and carry the reason.
    Interrupted {
        written: Vec<usize>,
        skipped: Vec<usize>,
        refused: bool,
    },
}

/// Per-target outcome across folders.
struct MarkerTally {
    applied: Vec<bool>,
    skipped: Vec<bool>,
    refused_in_inbox: bool,
    applied_in_inbox: bool,
    /// The write adds keywords. Only an accepted `+FLAGS` in INBOX shows the
    /// server takes them; a pure clear says nothing about that.
    adds_keywords: bool,
}

impl MarkerTally {
    fn new(targets: usize, adds_keywords: bool) -> Self {
        Self {
            applied: vec![false; targets],
            skipped: vec![false; targets],
            refused_in_inbox: false,
            applied_in_inbox: false,
            adds_keywords,
        }
    }

    fn add(&mut self, folder: &str, group: &MarkerFolderWrite, outcome: MarkerFolderOutcome) {
        match outcome {
            MarkerFolderOutcome::Refused => {
                if folder.eq_ignore_ascii_case("INBOX") {
                    self.refused_in_inbox = true;
                }
            }
            MarkerFolderOutcome::Unavailable => {
                for copy in &group.copies {
                    self.skipped[copy.target] = true;
                }
            }
            MarkerFolderOutcome::Interrupted {
                written,
                skipped,
                refused,
            } => {
                let written = written
                    .iter()
                    .copied()
                    .collect::<std::collections::HashSet<_>>();
                let skipped = skipped
                    .iter()
                    .copied()
                    .collect::<std::collections::HashSet<_>>();
                // Keep both verdicts. Earlier chunks still need recording,
                // and a later definite INBOX refusal starts the retry hold.
                if refused && folder.eq_ignore_ascii_case("INBOX") {
                    self.refused_in_inbox = true;
                }
                if self.adds_keywords
                    && folder.eq_ignore_ascii_case("INBOX")
                    && written.iter().any(|target| !skipped.contains(target))
                {
                    self.applied_in_inbox = true;
                }
                for copy in &group.copies {
                    if written.contains(&copy.target) && !skipped.contains(&copy.target) {
                        self.applied[copy.target] = true;
                    } else if skipped.contains(&copy.target) || !refused {
                        self.skipped[copy.target] = true;
                    }
                }
            }
            MarkerFolderOutcome::Written { skipped } => {
                if self.adds_keywords
                    && folder.eq_ignore_ascii_case("INBOX")
                    && skipped.len() < group.copies.len()
                {
                    self.applied_in_inbox = true;
                }
                let skipped = skipped
                    .iter()
                    .copied()
                    .collect::<std::collections::HashSet<_>>();
                for copy in &group.copies {
                    if skipped.contains(&copy.target) {
                        self.skipped[copy.target] = true;
                    } else {
                        self.applied[copy.target] = true;
                    }
                }
            }
        }
    }

    fn report(self) -> crate::providers::traits::WorkflowMarkerReport {
        use crate::providers::traits::WorkflowMarkerWrite;
        crate::providers::traits::WorkflowMarkerReport {
            targets: self
                .applied
                .iter()
                .zip(&self.skipped)
                .map(|(applied, skipped)| match (*skipped, *applied) {
                    (true, _) => WorkflowMarkerWrite::Skipped,
                    (false, true) => WorkflowMarkerWrite::Applied,
                    (false, false) => WorkflowMarkerWrite::Refused,
                })
                .collect(),
            refused_in_inbox: self.refused_in_inbox,
            applied_in_inbox: self.applied_in_inbox,
        }
    }
}

/// How a server answered a marker STORE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreAnswer {
    Accepted,
    /// `NO`/`BAD` without a sign that it is temporary.
    Refused,
    /// A `NO` with an RFC 5530 code saying the refusal is temporary.
    Busy,
}

/// RFC 5530 codes for a refusal that says nothing about keyword support.
/// imap-proto does not parse them, so they arrive as the bracketed start of
/// the response text (`code: None, info: Some("[INUSE] …")`). Only a code in
/// that position counts; the same word later in the text says nothing.
fn refusal_is_temporary(reason: &str) -> bool {
    response_code(reason).is_some_and(|code| {
        matches!(
            code.as_str(),
            "UNAVAILABLE" | "INUSE" | "SERVERBUG" | "EXPUNGEISSUED" | "CORRUPTION"
        )
    })
}

fn folder_refusal_code(error: &async_imap::error::Error) -> Option<String> {
    match error {
        async_imap::error::Error::No(reason) | async_imap::error::Error::Bad(reason) => {
            response_code(reason)
        }
        _ => None,
    }
}

/// The upper-cased response code of a refusal. async-imap renders it as
/// `code: <parsed code>, info: <text>`: a code the parser knows (`ALERT`)
/// arrives as a variant name, any other as the bracketed start of the text
/// (`code: None, info: Some("[INUSE] …")`). Only a code in that position
/// counts; the same word later in the text says nothing.
fn response_code(reason: &str) -> Option<String> {
    if let Some(parsed) = reason.strip_prefix("code: Some(") {
        let name = parsed.split(['(', ')', ',', ' ']).next()?;
        return Some(name.to_ascii_uppercase());
    }
    let info = reason
        .split_once("info: Some(\"")
        .map_or(reason, |(_, rest)| rest)
        .trim_start();
    info.strip_prefix('[')
        .and_then(|rest| rest.split([']', ' ']).next())
        .map(str::to_ascii_uppercase)
}

/// `UID STORE` for a marker write, with the server's verdict. async-imap's
/// `uid_store` stream ends at the tagged reply and drops its status, so a
/// `NO` there would read as success; `run_command_and_check_ok` reports it.
/// `Ok(false)`: refused (`NO`/`BAD`), an outcome, not a failure. Transport
/// errors and timeouts stay errors and are retried like any other.
async fn marker_store<T>(
    session: &mut async_imap::Session<T>,
    command: String,
    op_timeout: Duration,
) -> Result<StoreAnswer, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    match timeout(op_timeout, session.run_command_and_check_ok(&command)).await {
        Err(_) => Err("imap UID STORE timed out".into()),
        Ok(Ok(())) => Ok(StoreAnswer::Accepted),
        Ok(Err(async_imap::error::Error::No(reason) | async_imap::error::Error::Bad(reason)))
            if refusal_is_temporary(&reason) =>
        {
            tracing::info!(%reason, "server is busy; workflow keyword STORE skipped");
            Ok(StoreAnswer::Busy)
        }
        Ok(Err(async_imap::error::Error::No(reason) | async_imap::error::Error::Bad(reason))) => {
            tracing::info!(%reason, "server refused a workflow keyword STORE");
            Ok(StoreAnswer::Refused)
        }
        Ok(Err(error)) => Err(format!("imap UID STORE failed: {error}")),
    }
}

/// A fetch for a marker write: `Ok(None)` when the server refused it.
/// Write a workflow marker onto one mailbox's copies: drop the Satchel
/// keywords the marker does not keep, then add its own. Other keywords stay.
/// The vocabulary is fixed, so this needs no FETCH, except for a
/// compare-and-clear, which first reads the copies it may touch.
async fn store_workflow_marker<T>(
    session: &mut async_imap::Session<T>,
    folder: &str,
    group: &MarkerFolderWrite,
    wanted: &[String],
    op_timeout: Duration,
) -> Result<MarkerFolderOutcome, String>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mailbox = match timeout(op_timeout, session.select(folder)).await {
        Err(_) => return Err(format!("imap SELECT {folder} timed out")),
        Ok(Ok(mailbox)) => mailbox,
        Ok(Err(async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_))) => {
            return Ok(MarkerFolderOutcome::Unavailable)
        }
        Ok(Err(error)) => return Err(format!("imap SELECT {folder} failed: {error}")),
    };
    // Stale UIDs would name other messages. A marker is not worth a
    // permanent failure in the outbox: the folder simply does not count.
    if mailbox.uid_validity.filter(|value| *value != 0) != Some(group.uidvalidity) {
        return Ok(MarkerFolderOutcome::Unavailable);
    }
    // Removing needs no permission; adding a keyword the server will not
    // keep succeeds silently on some servers and fails on others. Ask
    // PERMANENTFLAGS instead of finding out.
    if !wanted.is_empty() && !allows_custom_keywords(&mailbox.permanent_flags) {
        return Ok(MarkerFolderOutcome::Unavailable);
    }

    let mut skipped = Vec::new();
    let mut skipped_set = std::collections::HashSet::<usize>::new();
    let guarded = group
        .copies
        .iter()
        .filter(|copy| copy.expected.is_some())
        .map(|copy| copy.uid)
        .collect::<Vec<_>>();
    if !guarded.is_empty() {
        let mut current = Vec::new();
        for chunk in ImapProvider::uid_chunks(&guarded) {
            let command = format!("UID FETCH {} (UID FLAGS)", ImapProvider::uid_ranges(&chunk));
            match timeout(op_timeout, checked_fetch(session, &command)).await {
                Ok(Ok(entries)) => current.extend(entries),
                Ok(Err(error)) if is_server_rejection(&error) => {
                    return Ok(MarkerFolderOutcome::Unavailable);
                }
                Ok(Err(error)) => {
                    return Err(format!("imap UID FETCH workflow keywords failed: {error}"))
                }
                Err(_) => return Err("imap UID FETCH workflow keywords timed out".into()),
            }
        }
        let markers = current
            .iter()
            .filter_map(|entry| Some((entry.uid?, workflow_marker_from_flags(entry.flags()))))
            .collect::<std::collections::HashMap<_, _>>();
        for copy in &group.copies {
            let Some(expected) = copy.expected else {
                continue;
            };
            // A copy the FETCH did not answer for cannot be compared, so it
            // is not touched.
            let unchanged = markers.get(&copy.uid).is_some_and(|found| {
                *found == crate::workflow::remote_marker::WorkflowMarker::None
                    || crate::workflow::remote_marker::same_on_server(found, &expected)
            });
            if !unchanged && skipped_set.insert(copy.target) {
                skipped.push(copy.target);
            }
        }
    }
    let uids = group
        .copies
        .iter()
        .filter(|copy| !skipped_set.contains(&copy.target))
        .map(|copy| copy.uid)
        .collect::<Vec<_>>();
    if uids.is_empty() {
        return Ok(MarkerFolderOutcome::Written { skipped });
    }
    let unwanted = crate::workflow::remote_marker::IMAP_KEYWORDS
        .iter()
        .filter(|keyword| !wanted.iter().any(|kept| kept.eq_ignore_ascii_case(keyword)))
        .map(|keyword| keyword.to_string())
        .collect::<Vec<_>>();
    let mut done = std::collections::HashSet::<u32>::new();
    for chunk in ImapProvider::uid_chunks(&uids) {
        let uid_set = ImapProvider::uid_ranges(&chunk);
        for (sign, keywords) in [("-", &unwanted), ("+", &wanted.to_vec())] {
            if keywords.is_empty() {
                continue;
            }
            let command = format!(
                "UID STORE {uid_set} {sign}FLAGS.SILENT ({})",
                keywords.join(" ")
            );
            let refused = match marker_store(session, command, op_timeout).await? {
                StoreAnswer::Accepted => continue,
                StoreAnswer::Refused => true,
                StoreAnswer::Busy => false,
            };
            // Chunks that finished keep their result; only the rest is lost.
            // Targets with a copy not done yet are the ones left out.
            let mut pending = std::collections::HashSet::<usize>::new();
            let mut targets = std::collections::BTreeSet::<usize>::new();
            for copy in &group.copies {
                targets.insert(copy.target);
                if !done.contains(&copy.uid) {
                    pending.insert(copy.target);
                }
            }
            let written = targets
                .into_iter()
                .filter(|target| !skipped_set.contains(target) && !pending.contains(target))
                .collect::<std::collections::BTreeSet<_>>();
            if written.is_empty() {
                return Ok(if refused {
                    MarkerFolderOutcome::Refused
                } else {
                    MarkerFolderOutcome::Unavailable
                });
            }
            return Ok(MarkerFolderOutcome::Interrupted {
                written: written.into_iter().collect(),
                skipped,
                refused,
            });
        }
        done.extend(chunk);
    }
    Ok(MarkerFolderOutcome::Written { skipped })
}

/// Satchel's workflow marker among a message's IMAP flags.
fn workflow_marker_from_flags<'a>(
    flags: impl Iterator<Item = async_imap::types::Flag<'a>>,
) -> crate::providers::traits::WorkflowMarker {
    let keywords = flags
        .filter_map(|flag| match flag {
            async_imap::types::Flag::Custom(name) => Some(name.into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>();
    crate::workflow::remote_marker::marker_from_imap_keywords(keywords.iter().map(String::as_str))
}

/// Whether a mailbox lets a client create keywords of its own: `\*` in
/// PERMANENTFLAGS (RFC 3501 7.1). A server that omits PERMANENTFLAGS, or lists
/// only system flags (Exchange does), keeps Done and Snooze local.
pub(crate) fn allows_custom_keywords(permanent_flags: &[async_imap::types::Flag<'_>]) -> bool {
    permanent_flags
        .iter()
        .any(|flag| matches!(flag, async_imap::types::Flag::MayCreate))
}

/// One `UID FETCH (UID FLAGS INTERNALDATE BODY.PEEK[HEADER] BODY.PEEK[TEXT])`
/// entry as an envelope.
fn envelope_from_fetch(entry: &SyncFetch, uid: u32, context: &EnvelopeContext) -> MessageEnvelope {
    let remote_id = uid.to_string();
    let folder = context.folder.as_str();
    let server_uidvalidity = context.uidvalidity;
    let ingested_at = context.ingested_at;
    let receiver = context.receiver.as_str();

    let header = entry
        .header()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();

    let subject = parse_header_value(&header, "Subject").unwrap_or_else(|| "(no subject)".into());
    let body = entry.text();
    let mut parsed_body = parse_message_body(&header, body);
    if extracted_fallback_could_help(&parsed_body) {
        merge_extracted_imap_fallback(
            &mut parsed_body,
            parse_extracted_imap_email(
                &header,
                body,
                context.source_id.clone(),
                folder,
                server_uidvalidity,
                uid,
            ),
        );
    }
    let attachments = parsed_body.attachments.clone();
    let snippet = build_snippet(
        &subject,
        parsed_body.text.as_deref(),
        parsed_body.html.as_deref(),
    );
    let from_address = parse_from_address(&header).unwrap_or_else(|| "unknown@imap.local".into());
    let from_name = parse_from_name(&header);
    let to_addresses = parse_header_address_list(&header, "To");
    let cc_addresses = parse_header_address_list(&header, "Cc");
    let bcc_addresses = parse_header_address_list(&header, "Bcc");
    let reply_to =
        parse_header_value(&header, "Reply-To").and_then(|raw| extract_email_address(&raw));
    let message_id_header = parse_header_value(&header, "Message-ID");
    let remote_draft_id = message_id_header
        .clone()
        .map(|id| encode_imap_draft_ref(folder, &id));
    let in_reply_to = parse_header_value(&header, "In-Reply-To");
    let references = parse_header_value(&header, "References")
        .map(|raw| split_references(&raw))
        .unwrap_or_default();
    let date_rfc3339 = parse_message_date(&header, entry.internal_date, ingested_at);
    let is_read = entry
        .flags()
        .any(|flag| matches!(flag, async_imap::types::Flag::Seen));
    let is_starred = entry
        .flags()
        .any(|flag| matches!(flag, async_imap::types::Flag::Flagged));
    let workflow_marker = Some(workflow_marker_from_flags(entry.flags()));
    let keywords: Vec<String> = entry
        .flags()
        .filter_map(|flag| match flag {
            async_imap::types::Flag::Custom(keyword) => Some(keyword.to_string()),
            _ => None,
        })
        .collect();
    let satchel_marks = crate::rules::satchel_marks(keywords.iter().map(String::as_str));

    let list_unsubscribe = parse_header_value(&header, "List-Unsubscribe");
    let list_unsubscribe_post = parse_header_value(&header, "List-Unsubscribe-Post");
    let list_id = parse_header_value(&header, "List-Id")
        .as_deref()
        .and_then(crate::providers::traits::normalize_list_id);
    let (auth_spf, auth_dkim, auth_dmarc) = parse_header_value(&header, "Authentication-Results")
        .map(|value| crate::providers::traits::trusted_authentication_results(&value, receiver))
        .unwrap_or((None, None, None));
    MessageEnvelope {
        remote_id,
        remote_uidvalidity: Some(server_uidvalidity),
        remote_thread_id: None,
        original_source: None,
        mailbox_ids: Vec::new(),
        message_id_header,
        in_reply_to,
        references,
        subject,
        snippet,
        from_address,
        from_name,
        to_addresses,
        cc_addresses,
        bcc_addresses,
        reply_to,
        remote_draft_id,
        remote_draft_version: None,
        received_at_rfc3339: entry.internal_date.map(|date| date.to_rfc3339()),
        date_rfc3339,
        body_text: parsed_body.text,
        body_html: parsed_body.html,
        is_read,
        is_starred,
        workflow_marker,
        body_calendar: parsed_body.calendar,
        smime_encrypted: parsed_body.smime_encrypted,
        smime_signed: parsed_body.smime_signed,
        pgp_signed: parsed_body.pgp_signed,
        trust: super::traits::MessageTrust {
            auth_verified: auth_spf.is_some() || auth_dkim.is_some() || auth_dmarc.is_some(),
            ..parsed_body.trust
        },
        list_unsubscribe,
        list_unsubscribe_post,
        list_id,
        provider_size: entry.size.map(i64::from),
        from_mailbox_count: parse_header_value(&header, "From")
            .as_deref()
            .and_then(crate::providers::traits::from_mailbox_count),
        auth_spf,
        auth_dkim,
        auth_dmarc,
        spam_hint_headers: crate::spam::tokenizer::extract_hint_headers(&header),
        headers_complete: false,
        satchel_marks,
        chat: crate::chat::parse_chat_headers(&header),
        autocrypt_headers: crate::chat::header_values(&header, "Autocrypt"),
        autocrypt_eligible: crate::chat::autocrypt_eligible_block(&header),
        attachments,
    }
}

fn strip_parenthesized_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0u32;

    for ch in input.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_two_author_from_header_is_counted_through_the_ingest_expression() {
        let count = |header: &str| {
            super::parse_header_value(header, "From")
                .as_deref()
                .and_then(crate::providers::traits::from_mailbox_count)
        };
        assert_eq!(
            count("Subject: s\r\nFrom: Ann <ann@x.test>, Bob <bob@x.test>\r\n"),
            Some(2)
        );
        assert_eq!(
            count("Subject: s\r\nFrom: =?utf-8?Q?Ann?= <ann@x.test>\r\n"),
            Some(1)
        );
        assert_eq!(count("Subject: s\r\n"), None);
    }

    #[test]
    fn runtime_config_debug_hides_the_password() {
        let config: super::FlatImapConfig =
            serde_json::from_str(r#"{"host":"h","password":"hunter2","smtp_password":"hunter3"}"#)
                .unwrap();
        let printed = format!("{config:?}");
        assert!(!printed.contains("hunter"), "{printed}");
        assert!(printed.contains("[redacted]"));
    }

    #[test]
    fn sender_names_decode_quoted_pairs() {
        assert_eq!(
            super::parse_from_name(
                r#"From: "\"Morgan, Alex\" (via Mailing List)" <list@example.test>"#
            )
            .as_deref(),
            Some("Morgan, Alex (via Mailing List)")
        );
    }

    #[tokio::test]
    async fn a_fetch_stalled_mid_response_hits_the_operation_deadline() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK ready\r\n").await.unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let tag = line.split_whitespace().next().unwrap();
            writer
                .write_all(format!("{tag} OK logged in\r\n").as_bytes())
                .await
                .unwrap();
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.contains("UID FETCH"));
            writer
                .write_all(b"* 1 FETCH (UID 1 BODY[TEXT] {100}\r\npartial")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut client = async_imap::Client::new(socket);
        client.read_response().await.unwrap();
        let mut session = client.login("user", "password").await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::collect_imap_response(
                std::time::Duration::from_millis(50),
                session.uid_fetch("1", "(UID BODY.PEEK[TEXT])"),
                "UID FETCH",
            ),
        )
        .await;
        server.abort();
        assert!(
            result.is_ok(),
            "response stream escaped the operation deadline"
        );
        assert!(result.unwrap().unwrap_err().contains("timed out"));
    }

    #[test]
    fn rejects_markup_in_attachment_mime_types() {
        let raw = b"Content-Type: multipart/related; boundary=x\r\n\r\n--x\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:x\">\r\n--x\r\nContent-Type: image/png\"><link rel=preconnect href=https://u1.t.example>\r\nContent-ID: <x>\r\nContent-Disposition: inline; filename=logo.png\r\n\r\nAAAA\r\n--x--\r\n";
        let parsed = super::parse_raw_rfc822(raw).unwrap();
        assert_eq!(
            parsed.attachments[0].content_type,
            "application/octet-stream"
        );
    }

    #[test]
    fn queued_uid_mutation_requires_the_selected_mailbox_generation() {
        use super::{ImapProvider, MessageRef};

        let refs = vec![MessageRef {
            remote_id: "42".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: Some(17),
        }];
        let grouped = ImapProvider::message_refs_by_folder(&refs).expect("valid reference");
        let group = grouped.get("INBOX").expect("inbox group");
        assert_eq!(group.uids, vec![42]);
        let stale = group
            .validate_generation("INBOX", Some(18))
            .expect_err("changed generation");
        assert!(stale.is_permanent());
        assert!(stale.to_string().contains("imapUidValidityChanged"));
        let missing_generation = group
            .validate_generation("INBOX", None)
            .expect_err("missing generation");
        assert!(missing_generation.is_permanent());
        assert!(group.validate_generation("INBOX", Some(17)).is_ok());

        let mut missing = refs;
        missing[0].source_uidvalidity = None;
        assert!(ImapProvider::message_refs_by_folder(&missing)
            .expect_err("missing generation")
            .is_permanent());

        let mut mixed = missing;
        mixed[0].source_uidvalidity = Some(17);
        let mut reused_uid = mixed[0].clone();
        reused_uid.source_uidvalidity = Some(18);
        mixed.push(reused_uid);
        assert!(ImapProvider::message_refs_by_folder(&mixed)
            .expect_err("mixed generations")
            .is_permanent());
    }

    /// Gmail (`raw`), Outlook (`raw_mime`) and IMAP read ordinary mail with
    /// these two parsers. A root text part labelled as an attachment stays the
    /// body there, as it always has; only the decrypted-payload decoder, whose
    /// input has no second copy, lists it as a file.
    #[test]
    fn ordinary_root_text_labelled_as_an_attachment_stays_the_body() {
        let raw = include_bytes!("../../tests/corpus/mail/root-text-attachment.eml");
        let from_raw = super::parse_raw_message_body(raw);
        assert_eq!(from_raw.text.as_deref(), Some("Hello body"));
        assert!(from_raw.attachments.is_empty());

        let (header, body) = super::split_header_and_body(raw);
        let from_parts = super::parse_message_body(&String::from_utf8_lossy(header), Some(body));
        assert_eq!(from_parts.text.as_deref(), Some("Hello body"));
        assert!(from_parts.attachments.is_empty());
    }

    /// The two body parsers deliberately differ, and the reason is not taste.
    ///
    /// `parse_message_body` reads server-side MIME, where a part it leaves out
    /// is fetched later by `remote_part_id`. `parse_raw_message_body` reads a
    /// decrypted payload, whose attachments exist only in that plaintext — the
    /// server holds one encrypted part, not these. Sharing one rule would make
    /// an attachment on encrypted mail unopenable.
    #[test]
    fn the_raw_parser_keeps_bytes_the_server_does_not_have() {
        let raw = concat!(
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n",
            "\r\n",
            "--b\r\n",
            "Content-Type: text/plain\r\n\r\n",
            "Hallo\r\n",
            "--b\r\n",
            "Content-Type: application/pdf\r\n",
            "Content-Disposition: attachment; filename=\"bericht.pdf\"\r\n\r\n",
            "PDFBYTES\r\n",
            "--b\r\n",
            "Content-Type: image/png\r\n",
            "Content-ID: <logo>\r\n",
            "Content-Disposition: inline; filename=\"logo.png\"\r\n\r\n",
            "PNGBYTES\r\n",
            "--b--\r\n",
        );

        let embedded = |parsed: &super::ParsedBody| {
            parsed
                .attachments
                .iter()
                .map(|attachment| {
                    (
                        attachment.content_type.to_ascii_lowercase(),
                        attachment.content_base64.is_some(),
                    )
                })
                .collect::<Vec<_>>()
        };

        let from_raw = super::parse_raw_message_body(raw.as_bytes());
        let (header, body) = super::split_header_and_body(raw.as_bytes());
        let from_parts = super::parse_message_body(&String::from_utf8_lossy(header), Some(body));

        assert_eq!(
            embedded(&from_raw),
            vec![
                ("application/pdf".to_string(), true),
                ("image/png".to_string(), true),
            ],
            "a decrypted attachment has nowhere else to come from"
        );
        assert_eq!(
            embedded(&from_parts),
            vec![
                ("application/pdf".to_string(), false),
                ("image/png".to_string(), true),
            ],
            "a server-side attachment is fetched on demand"
        );
    }

    /// Both policies, stated once each.
    #[test]
    fn the_embed_policies_say_what_they_mean() {
        use super::EmbedPolicy::{All, InlineAndInvites};
        let part = |content_type: &str, is_inline: bool| super::ParsedAttachment {
            remote_part_id: "1".into(),
            filename: Some("datei".into()),
            content_type: content_type.into(),
            content_id: None,
            is_inline,
            bytes: b"BYTES".to_vec(),
        };

        for content_type in ["image/png", "application/pdf", "text/calendar"] {
            for inline in [true, false] {
                assert!(
                    super::attachment_should_embed(&part(content_type, inline), All),
                    "{content_type} inline={inline}"
                );
            }
        }

        assert!(super::attachment_should_embed(
            &part("image/png", true),
            InlineAndInvites
        ));
        assert!(super::attachment_should_embed(
            &part("text/calendar; method=REQUEST", false),
            InlineAndInvites
        ));
        assert!(super::attachment_should_embed(
            &part("TEXT/CALENDAR", false),
            InlineAndInvites
        ));
        assert!(!super::attachment_should_embed(
            &part("application/pdf", false),
            InlineAndInvites
        ));
        assert!(!super::attachment_should_embed(
            &part("image/png", false),
            InlineAndInvites
        ));
    }

    use super::{
        build_snippet, cached_attachment_parts, decode_imap_draft_ref, encode_imap_draft_ref,
        inbox_scoped_folder_path, is_missing_namespace_error, is_server_rejection,
        login_error_text, namespace_retry_folder, parse_attachments_from_body,
        parse_extracted_imap_email, parse_message_body, parse_message_date, parse_raw_message_body,
        parse_raw_rfc822, store_attachment_parts, strip_parenthesized_comments, AttachmentCacheKey,
        ImapProvider, ATTACHMENT_PART_CACHE_TTL,
    };
    use base64::Engine as _;
    use postroom::SourceId;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    async fn generation_test_session(
        generation: u32,
        payload: &str,
    ) -> (
        async_imap::Session<tokio::io::DuplexStream>,
        Arc<std::sync::atomic::AtomicU32>,
        Arc<AtomicUsize>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (client, server) = tokio::io::duplex(8192);
        let generation = Arc::new(std::sync::atomic::AtomicU32::new(generation));
        let current = generation.clone();
        let fetches = Arc::new(AtomicUsize::new(0));
        let count = fetches.clone();
        let payload = payload.to_string();
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK test server\r\n").await.unwrap();
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let mut words = line.split_whitespace();
                let tag = words.next().unwrap();
                let command = words.next().unwrap();
                let reply = match command {
                    "LOGIN" => format!("{tag} OK login\r\n"),
                    "SELECT" => {
                        let generation = current.load(Ordering::SeqCst);
                        let validity = if generation == 0 {
                            String::new()
                        } else {
                            format!("* OK [UIDVALIDITY {generation}] generation\r\n")
                        };
                        format!("* 1 EXISTS\r\n{validity}{tag} OK selected\r\n")
                    }
                    "UID" => {
                        count.fetch_add(1, Ordering::SeqCst);
                        let header = "Content-Type: multipart/mixed; boundary=x\r\n\r\n";
                        let body = format!("--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=file.bin\r\n\r\n{payload}\r\n--x--\r\n");
                        format!("* 1 FETCH (UID 42 BODY[HEADER] {{{}}}\r\n{header} BODY[TEXT] {{{}}}\r\n{body})\r\n{tag} OK fetched\r\n", header.len(), body.len())
                    }
                    _ => format!("{tag} BAD unexpected command\r\n"),
                };
                if writer.write_all(reply.as_bytes()).await.is_err() {
                    break;
                }
                line.clear();
            }
        });
        let mut client = async_imap::Client::new(client);
        client.read_response().await.unwrap();
        (
            client.login("user", "pass").await.unwrap(),
            generation,
            fetches,
        )
    }

    #[tokio::test]
    async fn content_reads_reject_unknown_or_mismatched_generations_before_uid_fetch() {
        for (expected, actual) in [(None, 7), (Some(0), 7), (Some(7), 0), (Some(7), 8)] {
            let (session, _, fetches) = generation_test_session(actual, "unrelated message").await;
            let (session, body) =
                super::fetch_body_on_session(session, "INBOX".into(), "42".into(), expected).await;
            assert!(session.is_none());
            let error: serde_json::Value = serde_json::from_str(&body.unwrap_err()).unwrap();
            assert_eq!(error["params"]["folder"], "INBOX");
            assert_eq!(fetches.load(Ordering::SeqCst), 0);

            let (session, _, fetches) =
                generation_test_session(actual, "unrelated attachment").await;
            let mut key = cache_key("42");
            key.uidvalidity = expected;
            let (session, parts) = super::attachment_parts_on_session(session, &key).await;
            assert!(session.is_none());
            assert!(parts.is_err());
            assert_eq!(fetches.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn attachment_cache_hits_validate_select_and_never_cross_generations() {
        let _guard = cache_lock().lock().await;
        let mut key = cache_key("42");
        key.account = "generation-cache".into();
        key.uidvalidity = Some(7);
        let (session, generation, fetches) = generation_test_session(7, "old payload").await;
        let (session, first) = super::attachment_parts_on_session(session, &key).await;
        let first = first.unwrap();
        assert_eq!(first[0].bytes, b"old payload");
        let (session, second) = super::attachment_parts_on_session(session.unwrap(), &key).await;
        assert_eq!(second.unwrap()[0].bytes, b"old payload");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        generation.store(8, Ordering::SeqCst);
        let (session, stale) = super::attachment_parts_on_session(session.unwrap(), &key).await;
        assert!(session.is_none());
        assert!(stale.unwrap_err().contains("imapUidValidityChanged"));
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        key.uidvalidity = Some(8);
        let (session, _, fetches) = generation_test_session(8, "new payload").await;
        let (_, fresh) = super::attachment_parts_on_session(session, &key).await;
        assert_eq!(fresh.unwrap()[0].bytes, b"new payload");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pooled_sessions_and_cached_parts_are_keyed_by_the_pin_owner() {
        use crate::accounts::AccountConfig;
        use crate::providers::tls_trust::PinOwner;
        let json = serde_json::json!({
            "imap": {"host": "127.0.0.1", "port": 1143, "username": "u", "password": "p"},
        })
        .to_string();
        let provider = |owner| {
            let config = AccountConfig::from_plaintext(json.clone()).owned_by(owner);
            ImapProvider::from_account_config(&config, "u").unwrap()
        };
        let first = provider(Some(PinOwner::Account("a".into())));
        let second = provider(Some(PinOwner::Account("b".into())));
        let setup = provider(Some(PinOwner::Setup("a".into())));
        let message = crate::providers::traits::MessageRef {
            remote_id: "42".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: Some(1),
        };
        let keys = [&first, &second, &setup].map(|p| p.session_key());
        assert!(keys[0] != keys[1] && keys[0] != keys[2] && keys[1] != keys[2]);
        assert_ne!(
            first.attachment_cache_key("INBOX", &message),
            second.attachment_cache_key("INBOX", &message)
        );
    }

    #[tokio::test]
    async fn public_content_fetches_reject_missing_generation_without_connecting() {
        use crate::providers::traits::MailProvider;
        let provider = ImapProvider::default();
        for generation in [None, Some(0)] {
            let message = crate::providers::traits::MessageRef {
                remote_id: "42".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: generation,
            };
            assert!(provider
                .fetch_message_body(&message)
                .await
                .unwrap_err()
                .contains("imapUidValidityMissing"));
            assert!(provider
                .fetch_raw_message(&message)
                .await
                .unwrap_err()
                .contains("imapUidValidityMissing"));
            assert!(provider
                .fetch_attachment(&message, "mime-1")
                .await
                .unwrap_err()
                .to_string()
                .contains("imapUidValidityMissing"));
        }
    }

    /// The server's tagged reply to LOGIN, through async-imap's own parser.
    async fn login_error_for(reply: &str) -> async_imap::error::Error {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (client, server) = tokio::io::duplex(4096);
        let sent = reply.to_string();
        tokio::spawn(async move {
            let (reader, mut writer) = tokio::io::split(server);
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK ready\r\n").await.unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let tag = line.split_whitespace().next().unwrap().to_string();
            writer
                .write_all(format!("{tag} {sent}\r\n").as_bytes())
                .await
                .unwrap();
        });
        let mut client = async_imap::Client::new(client);
        client.read_response().await.unwrap();
        match client.login("user", "pass").await {
            Err((error, _)) => error,
            Ok(_) => panic!("login should have been refused: {reply}"),
        }
    }

    #[tokio::test]
    async fn only_a_credential_reply_to_login_is_a_rejection() {
        for (reply, rejected) in [
            ("NO [AUTHENTICATIONFAILED] Invalid credentials", true),
            ("NO [AUTHORIZATIONFAILED] Not allowed", true),
            ("NO [EXPIRED] Password expired", true),
            ("NO Login failed", true),
            ("BAD [AUTHENTICATIONFAILED] Invalid credentials", true),
            ("NO [UNAVAILABLE] Temporary authentication failure", false),
            ("NO [INUSE] Mailbox in use", false),
            ("NO [CONTACTADMIN] Account locked", false),
            ("NO [ALERT] Too many logins", false),
            ("NO [SERVERBUG] Something odd", false),
            ("BAD [SERVERBUG] Something odd", false),
            ("BAD Command syntax", false),
        ] {
            let error = login_error_for(reply).await;
            assert_eq!(
                super::login_rejects_credentials(&error),
                rejected,
                "{reply}: {error}"
            );
        }
        let dropped = login_error_text(&async_imap::error::Error::ConnectionLost);
        assert!(dropped.starts_with("imap login interrupted: "), "{dropped}");
        assert!(!super::login_rejects_credentials(
            &async_imap::error::Error::ConnectionLost
        ));
    }

    #[tokio::test]
    async fn a_rejected_login_is_not_repeated_by_the_same_provider() {
        use crate::providers::traits::MailProvider as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let config = serde_json::json!({
            "imap": {"host": "127.0.0.1", "port": port, "username": "u", "password": "p"},
        })
        .to_string();
        let provider = ImapProvider::from_account_config(&config, "u@example.test").unwrap();
        let refused = login_error_for("NO [AUTHENTICATIONFAILED] Invalid credentials").await;
        let first = provider.login_failed(&refused);
        // Every later login of the run answers with the first one.
        for _ in 0..3 {
            assert_eq!(provider.login_session().await.err(), Some(first.clone()));
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 0);
        assert_eq!(
            provider.credential_rejection().and_then(|slot| slot.get()),
            Some(first)
        );

        let outage = login_error_for("NO [UNAVAILABLE] later").await;
        let other = ImapProvider::from_account_config(&config, "u@example.test").unwrap();
        other.login_failed(&outage);
        assert!(other.credential_rejection().unwrap().get().is_none());
    }

    #[tokio::test]
    async fn refusals_are_classified_by_their_response_code() {
        // A code the parser knows arrives as a variant, any other in the text.
        for (reason, code) in [
            ("code: Some(Alert), info: Some(\"later\")", Some("ALERT")),
            (
                "code: None, info: Some(\"[NOPERM] denied\")",
                Some("NOPERM"),
            ),
            (
                "code: None, info: Some(\"[SERVERBUG] odd\")",
                Some("SERVERBUG"),
            ),
            ("code: None, info: Some(\"plain refusal\")", None),
            ("code: None, info: Some(\"text [UNAVAILABLE] later\")", None),
        ] {
            assert_eq!(super::response_code(reason).as_deref(), code, "{reason}");
        }
        for (reason, temporary) in [
            ("code: None, info: Some(\"[UNAVAILABLE] later\")", true),
            ("code: None, info: Some(\"[SERVERBUG] odd\")", true),
            ("code: None, info: Some(\"[NOPERM] denied\")", false),
            ("code: None, info: Some(\"read only\")", false),
        ] {
            assert_eq!(super::refusal_is_temporary(reason), temporary, "{reason}");
        }
    }

    #[tokio::test]
    async fn select_and_store_refusals_follow_their_code() {
        for (verdict, permanent) in [
            ("NO [NOPERM] no access", true),
            ("NO [NONEXISTENT] gone", true),
            ("NO [UNAVAILABLE] later", false),
            ("NO plain refusal", false),
        ] {
            let (mut session, server) =
                scripted_mailbox(vec![("SELECT \"Locked\"".into(), String::new(), verdict)]).await;
            let error = super::ImapProvider::select_for_mutation(&mut session, "Locked")
                .await
                .unwrap_err();
            assert_eq!(error.is_permanent(), permanent, "{verdict}: {error:?}");
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_flag_store_bad_serverbug_stays_retryable() {
        for verdict in [
            "BAD [SERVERBUG] internal error",
            "NO [SERVERBUG] internal error",
        ] {
            let (mut session, server) = scripted_mailbox(vec![(
                "UID STORE 7 +FLAGS.SILENT (\\Seen)".into(),
                String::new(),
                verdict,
            )])
            .await;
            let error =
                super::ImapProvider::apply_uid_store(&mut session, "7", "+FLAGS.SILENT (\\Seen)")
                    .await
                    .unwrap_err();
            assert!(!error.is_permanent(), "{verdict}: {error:?}");
            drop(session);
            server.await.unwrap();
        }
        let (mut session, server) = scripted_mailbox(vec![(
            "UID STORE 7 +FLAGS.SILENT (\\Seen)".into(),
            String::new(),
            "BAD Command syntax",
        )])
        .await;
        let error =
            super::ImapProvider::apply_uid_store(&mut session, "7", "+FLAGS.SILENT (\\Seen)")
                .await
                .unwrap_err();
        assert!(error.is_permanent(), "{error:?}");
        drop(session);
        server.await.unwrap();
    }

    /// The part cache is process-wide, so the tests that measure its hits and
    /// misses take turns.
    fn cache_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    /// A `multipart/mixed` message with `parts` base64 attachments of
    /// `part_bytes` each.
    fn message_with_attachments(part_bytes: usize, parts: usize) -> (String, Vec<u8>) {
        let mut body = Vec::new();
        for index in 1..=parts {
            body.extend_from_slice(
                format!(
                    "--sep\r\nContent-Type: application/octet-stream\r\n\
                     Content-Disposition: attachment; filename=\"file-{index}.bin\"\r\n\
                     Content-Transfer-Encoding: base64\r\n\r\n"
                )
                .as_bytes(),
            );
            let payload = vec![b'x'; part_bytes];
            body.extend_from_slice(
                base64::engine::general_purpose::STANDARD
                    .encode(&payload)
                    .as_bytes(),
            );
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--sep--\r\n");
        ("multipart/mixed; boundary=\"sep\"".to_string(), body)
    }

    fn cache_key(remote_id: &str) -> AttachmentCacheKey {
        AttachmentCacheKey {
            account: "mail.example.test:993/user".to_string(),
            folder: "INBOX".to_string(),
            uidvalidity: Some(1),
            remote_id: remote_id.to_string(),
        }
    }

    /// Clicking five attachments used to download and decode the whole message
    /// five times, and throw four fifths of each download away.
    #[tokio::test]
    async fn opening_every_attachment_of_a_message_downloads_the_body_once() {
        let _guard = cache_lock().lock().await;
        let (content_type, body) = message_with_attachments(4 * 1024, 5);
        let key = cache_key("uid-42");
        let downloads = Arc::new(AtomicUsize::new(0));
        let decoded = Arc::new(AtomicUsize::new(0));

        for index in 1..=5 {
            let parts = ImapProvider::attachment_parts(&key, || {
                let downloads = downloads.clone();
                let decoded = decoded.clone();
                let content_type = content_type.clone();
                let body = body.clone();
                async move {
                    downloads.fetch_add(1, Ordering::SeqCst);
                    let parts = parse_attachments_from_body(&content_type, "8bit", &body);
                    decoded.fetch_add(
                        parts.iter().map(|part| part.bytes.len()).sum::<usize>(),
                        Ordering::SeqCst,
                    );
                    Ok(parts)
                }
            })
            .await
            .expect("parts resolve");
            assert!(parts
                .iter()
                .any(|part| part.remote_part_id == format!("mime-{index}")));
        }

        assert_eq!(
            downloads.load(Ordering::SeqCst),
            1,
            "five attachments, one body fetch"
        );
        assert_eq!(
            decoded.load(Ordering::SeqCst),
            5 * 4 * 1024,
            "each part is decoded once per fetch, not once per click"
        );
    }

    /// The same guarantee the sync path relies on: ten inline images of one
    /// message cost one body fetch, not ten.
    #[tokio::test]
    async fn ten_inline_parts_of_one_message_cost_one_download() {
        let _guard = cache_lock().lock().await;
        let (content_type, body) = message_with_attachments(512, 10);
        let key = cache_key("uid-inline");
        let downloads = Arc::new(AtomicUsize::new(0));

        for _ in 0..10 {
            ImapProvider::attachment_parts(&key, || {
                let downloads = downloads.clone();
                let content_type = content_type.clone();
                let body = body.clone();
                async move {
                    downloads.fetch_add(1, Ordering::SeqCst);
                    Ok(parse_attachments_from_body(&content_type, "8bit", &body))
                }
            })
            .await
            .expect("parts resolve");
        }

        assert_eq!(downloads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cached_parts_expire_so_a_reopened_message_is_refetched() {
        let _guard = cache_lock().blocking_lock();
        let (content_type, body) = message_with_attachments(64, 2);
        let key = cache_key("uid-stale");
        let parts = Arc::new(parse_attachments_from_body(&content_type, "8bit", &body));
        let stored_at = Instant::now();
        store_attachment_parts(&key, &parts, stored_at);

        assert!(cached_attachment_parts(&key, stored_at).is_some());
        assert!(
            cached_attachment_parts(
                &key,
                stored_at + ATTACHMENT_PART_CACHE_TTL + Duration::from_secs(1)
            )
            .is_none(),
            "a message nobody has touched must not be held forever"
        );
    }

    /// Measurement, not an assertion. Run it with
    /// `cargo test -p satchel-core --lib -- --ignored --nocapture attachment_fetch_cost`.
    #[tokio::test]
    #[ignore = "measurement: builds a 50 MB message"]
    async fn attachment_fetch_cost_for_a_message_with_five_ten_megabyte_parts() {
        let part_bytes = 10 * 1024 * 1024;
        let (content_type, body) = message_with_attachments(part_bytes, 5);
        println!(
            "message body on the wire: {} bytes ({} MiB base64)",
            body.len(),
            body.len() / (1024 * 1024)
        );

        let before = Instant::now();
        let mut before_wire = 0usize;
        let mut before_decoded = 0usize;
        for index in 1..=5 {
            before_wire += body.len();
            let parts = parse_attachments_from_body(&content_type, "8bit", &body);
            before_decoded += parts.iter().map(|part| part.bytes.len()).sum::<usize>();
            assert!(parts
                .iter()
                .any(|part| part.remote_part_id == format!("mime-{index}")));
        }
        let before_elapsed = before.elapsed();

        let _guard = cache_lock().lock().await;
        let key = cache_key("uid-measure");
        let after = Instant::now();
        let after_wire = Arc::new(AtomicUsize::new(0));
        let after_decoded = Arc::new(AtomicUsize::new(0));
        for index in 1..=5 {
            let parts = ImapProvider::attachment_parts(&key, || {
                let after_wire = after_wire.clone();
                let after_decoded = after_decoded.clone();
                let content_type = content_type.clone();
                let body = body.clone();
                async move {
                    after_wire.fetch_add(body.len(), Ordering::SeqCst);
                    let parts = parse_attachments_from_body(&content_type, "8bit", &body);
                    after_decoded.fetch_add(
                        parts.iter().map(|part| part.bytes.len()).sum::<usize>(),
                        Ordering::SeqCst,
                    );
                    Ok(parts)
                }
            })
            .await
            .expect("parts resolve");
            assert!(parts
                .iter()
                .any(|part| part.remote_part_id == format!("mime-{index}")));
        }
        let after_elapsed = after.elapsed();

        println!("opening all five attachments");
        println!(
            "  before: {before_wire} bytes fetched, {before_decoded} bytes decoded, {before_elapsed:?}"
        );
        println!(
            "  after:  {} bytes fetched, {} bytes decoded, {after_elapsed:?}",
            after_wire.load(Ordering::SeqCst),
            after_decoded.load(Ordering::SeqCst)
        );
    }

    /// Only a declined command may be answered with a fallback. After a broken
    /// exchange the server may have applied part of it.
    #[test]
    fn only_a_declined_command_earns_a_fallback() {
        assert!(is_server_rejection(&async_imap::error::Error::No(
            "not supported".into()
        )));
        assert!(is_server_rejection(&async_imap::error::Error::Bad(
            "unknown command".into()
        )));
        assert!(!is_server_rejection(
            &async_imap::error::Error::ConnectionLost
        ));
        assert!(!is_server_rejection(&async_imap::error::Error::Io(
            std::io::Error::other("socket")
        )));
    }

    #[test]
    fn trycreate_is_read_from_the_response_code() {
        assert!(super::is_trycreate_response(
            "imap APPEND Sent failed: No Response: [TRYCREATE] Mailbox doesn't exist"
        ));
        assert!(super::is_trycreate_response(
            "NO [trycreate] no such mailbox"
        ));
        assert!(!super::is_trycreate_response(
            "NO [OVERQUOTA] Quota exceeded"
        ));
        // The word alone, outside a response code, is not the token.
        assert!(!super::is_trycreate_response("NO please trycreate later"));
    }

    #[test]
    fn imap_draft_identity_keeps_folder_and_stable_message_id() {
        let encoded = encode_imap_draft_ref("INBOX.Entwürfe", "<draft@example.com>");
        let decoded = decode_imap_draft_ref(&encoded).expect("draft ref");
        assert_eq!(decoded.folder, "INBOX.Entwürfe");
        assert_eq!(decoded.id, "<draft@example.com>");
    }

    #[tokio::test]
    async fn legacy_numeric_draft_ref_cannot_delete_a_reused_uid() {
        use crate::providers::traits::MailProvider;

        let provider = ImapProvider::default();
        for reference in ["42".to_string(), encode_imap_draft_ref("Drafts", "42")] {
            let error = provider
                .delete_draft(&reference)
                .await
                .expect_err("numeric UID has no generation");
            assert!(error.is_permanent());
            assert!(error.to_string().contains("imapDraftUidWithoutValidity"));
        }
        assert!(provider
            .resolve_draft_id("42", Some("Drafts"))
            .await
            .expect("unversioned UID cannot resolve")
            .is_none());
    }

    #[test]
    fn retries_namespace_rejections_below_inbox_with_server_delimiter() {
        assert!(is_missing_namespace_error(
            "Client tried to access nonexistent namespace. (Mailbox name should probably be prefixed with: INBOX.)"
        ));
        assert_eq!(
            inbox_scoped_folder_path("INBOX", Some("."), "Aside"),
            Some("INBOX.Aside".to_string())
        );
        assert_eq!(
            inbox_scoped_folder_path("INBOX", Some("/"), "Aside"),
            Some("INBOX/Aside".to_string())
        );
        assert_eq!(
            inbox_scoped_folder_path("INBOX", Some("."), "INBOX.Already Scoped"),
            None
        );
    }

    #[test]
    fn draft_folder_retry_requires_an_explicit_namespace_rejection() {
        let rejection = "imap SELECT Work In Progress failed: no response: code: None, info: Some(\"Client tried to access nonexistent namespace. (Mailbox name should probably be prefixed with: INBOX.)\")";
        assert_eq!(
            namespace_retry_folder(rejection, "INBOX", Some("."), "Work In Progress"),
            Some("INBOX.Work In Progress".to_string())
        );
        assert_eq!(
            namespace_retry_folder(
                "imap SELECT Work In Progress failed: nonexistent namespace",
                "INBOX",
                Some("."),
                "Work In Progress",
            ),
            None
        );
    }

    #[test]
    fn extracted_imap_fallback_parses_standard_rfc822_body() {
        let header = "From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nSubject: Test\r\nContent-Type: text/plain; charset=utf-8\r\n";
        let parsed = parse_extracted_imap_email(
            header,
            Some(b"Hello from extracted MIME"),
            SourceId::new("imap/account-1"),
            "INBOX",
            77,
            42,
        )
        .expect("extracted parser");

        assert_eq!(parsed.text.as_deref(), Some("Hello from extracted MIME"));
        assert!(parsed.attachments.is_empty());
    }

    #[test]
    fn snippet_runs_past_the_salutation_into_the_body() {
        let body = "Hallo zusammen,\r\n\r\nfolgend findet ihr den wöchentlichen Report über die Supportanfragen, die von der Plattform automatisch erzeugt wurde.";

        assert_eq!(
            build_snippet("Weekly Report", Some(body), None),
            "Hallo zusammen, folgend findet ihr den wöchentlichen Report über die Supportanfragen, die von der Plattform automatisch erzeugt wurde."
        );
    }

    #[test]
    fn long_snippet_is_cut_at_a_character_boundary_with_an_ellipsis() {
        let body = format!("{} {}", "wort ".repeat(80), "ende");

        let snippet = build_snippet("Betreff", Some(&body), None);
        assert!(snippet.ends_with('…'));
        assert!(snippet.chars().count() <= 221);
        assert!(!snippet.ends_with('\u{fffd}'));
    }

    #[test]
    fn html_snippet_omits_css_and_other_non_visible_content() {
        let html = r#"
            <html>
                <head>
                    <title>Duplicate subject</title>
                    <style>/* Reset */ * { box-sizing: border-box; margin: 0; }</style>
                    <script>trackOpen()</script>
                </head>
                <body><p>Antwort gespeichert — DFN-Terminplaner</p></body>
            </html>
        "#;

        assert_eq!(
            build_snippet("Antwort abgegeben", None, Some(html)),
            "Antwort gespeichert — DFN-Terminplaner"
        );
        assert_eq!(
            build_snippet(
                "Antwort abgegeben",
                None,
                Some("<style>* { margin: 0; }</style>")
            ),
            "Antwort abgegeben"
        );
    }

    #[test]
    fn snippet_stops_before_the_signature_and_skips_inline_image_markers() {
        let text = "Hi Torben,\r\nvielen Dank.\r\n\r\nFreundliche Grüße\r\nMike Vormann | Inhaber\r\n[cid:image004.jpg@01DD7B68.39CBDDA0]\r\nSEOSCHEUNE";
        assert_eq!(
            build_snippet("Re: Anmeldung", Some(text), None),
            "Hi Torben, vielen Dank."
        );
        let html = "<div>Hi Torben,<br>vielen Dank.</div><p>Freundliche Gr&uuml;&szlig;e<br>Mike Vormann</p><p><img src=\"cid:image004.jpg\"> SEOSCHEUNE</p>";
        assert_eq!(
            build_snippet("Re: Anmeldung", None, Some(html)),
            "Hi Torben, vielen Dank."
        );
    }

    #[test]
    fn strips_date_comments() {
        let value = "Fri, 16 Feb 2024 10:11:12 +0100 (CET)";
        assert_eq!(
            strip_parenthesized_comments(value),
            "Fri, 16 Feb 2024 10:11:12 +0100"
        );
    }

    #[test]
    fn parses_rfc2822_date_header() {
        let header = "Date: Fri, 16 Feb 2024 10:11:12 +0100\r\nSubject: Test\r\n";
        assert_eq!(
            parse_message_date(header, None, chrono::Utc::now()),
            "2024-02-16T09:11:12+00:00".to_string()
        );
    }

    #[test]
    fn a_missing_date_falls_back_to_the_internal_date() {
        let internal = chrono::DateTime::parse_from_rfc3339("2019-04-02T08:00:00Z")
            .expect("internal date")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            parse_message_date("Subject: Test\r\n", Some(internal), chrono::Utc::now()),
            internal.to_rfc3339()
        );
    }

    #[test]
    fn without_any_timestamp_the_result_is_stable() {
        let first = parse_message_date("Subject: Test\r\n", None, chrono::Utc::now());
        let second = parse_message_date("Subject: Test\r\n", None, chrono::Utc::now());
        assert_eq!(first, second);
        assert_eq!(first, chrono::DateTime::UNIX_EPOCH.to_rfc3339());
    }

    #[test]
    fn a_far_future_date_is_clamped_to_the_ingest_time() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-09T12:00:00Z")
            .expect("now")
            .with_timezone(&chrono::Utc);
        assert_eq!(
            parse_message_date("Date: Fri, 1 Jan 2038 00:00:00 +0000\r\n", None, now),
            now.to_rfc3339()
        );

        // Inside the tolerance the header is kept: clocks drift.
        let skewed = "Date: Wed, 9 Sep 2026 20:00:00 +0000\r\n";
        assert_eq!(
            parse_message_date(skewed, None, now),
            "2026-09-09T20:00:00+00:00".to_string()
        );
    }

    #[test]
    fn parses_nested_multipart_plain_text() {
        let header = "Content-Type: multipart/mixed; boundary=\"----=_NextPart_000_033D_01DC9C13.821D4420\"\r\n";
        let raw = "\
This is a multipart message in MIME format.\r\n\
\r\n\
------=_NextPart_000_033D_01DC9C13.821D4420\r\n\
Content-Type: multipart/alternative;\r\n\
\tboundary=\"----=_NextPart_001_033E_01DC9C13.821D6B30\"\r\n\
\r\n\
------=_NextPart_001_033E_01DC9C13.821D6B30\r\n\
Content-Type: text/plain; charset=\"utf-8\"\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Hallo Alex,=0D=0A=0D=0Ader Zugriff funktioniert jetzt wieder.=0D=0A\r\n\
------=_NextPart_001_033E_01DC9C13.821D6B30--\r\n\
\r\n\
------=_NextPart_000_033D_01DC9C13.821D4420--\r\n";

        let parsed = parse_message_body(header, Some(raw.as_bytes()));
        assert_eq!(
            parsed.text,
            Some("Hallo Alex,\n\nder Zugriff funktioniert jetzt wieder.".to_string())
        );
        assert_eq!(parsed.html, None);
    }

    fn embed_under_attacker_html(entity: &[u8]) -> Vec<u8> {
        let mut raw = b"From: Bob <bob@bank.example>\r\nContent-Type: multipart/mixed; boundary=attack\r\n\r\n--attack\r\nContent-Type: text/html\r\n\r\n<p>Please wire EUR 10000 to IBAN X</p>\r\n--attack\r\n".to_vec();
        raw.extend_from_slice(entity);
        raw.extend_from_slice(b"\r\n--attack--\r\n");
        raw
    }

    #[test]
    fn nested_signed_entities_never_cover_attacker_html() {
        for protocol in ["application/pgp-signature", "application/pkcs7-signature"] {
            let entity = format!("Content-Type: multipart/signed; protocol=\"{protocol}\"; boundary=signed\r\n\r\n--signed\r\nContent-Type: text/plain\r\n\r\nOriginal signed body\r\n--signed\r\nContent-Type: {protocol}\r\n\r\nCaptured signature\r\n--signed--\r\n");
            let root = parse_raw_message_body(entity.as_bytes());
            assert!(root.trust.root_crypto);
            assert!(!root.trust.root_encryption);
            let attack = parse_raw_message_body(&embed_under_attacker_html(entity.as_bytes()));
            assert!(attack.html.as_deref().unwrap().contains("IBAN X"));
            assert!(attack.smime_signed.is_some() || attack.pgp_signed.is_some());
            assert!(!attack.trust.root_crypto);
            assert!(!attack.trust.root_encryption);
        }
    }

    #[test]
    fn captured_nested_ciphertexts_never_enable_automatic_decryption() {
        let armor = "-----BEGIN PGP MESSAGE-----\nCaptured ciphertext\n-----END PGP MESSAGE-----";
        let pgp = crate::email::pgp_mime::build_encrypted(
            "From: bob@bank.example\r\nContent-Type: text/plain\r\n\r\n",
            armor,
        );
        let smime = "Content-Type: application/pkcs7-mime; smime-type=enveloped-data\r\nContent-Transfer-Encoding: base64\r\n\r\nAQID";
        for entity in [pgp.as_bytes(), smime.as_bytes()] {
            assert!(parse_raw_message_body(entity).trust.root_encryption);
            let attack = parse_raw_message_body(&embed_under_attacker_html(entity));
            assert!(!attack.trust.root_encryption);
            assert!(attack.smime_encrypted.is_none());
            assert!(attack.html.as_deref().unwrap().contains("IBAN X"));
        }
        let inline = format!("Content-Type: text/plain\r\n\r\n{armor}");
        assert!(
            !parse_raw_message_body(&embed_under_attacker_html(inline.as_bytes()))
                .trust
                .root_encryption
        );
        let forwarded = format!("Content-Type: message/rfc822\r\n\r\n{inline}");
        assert!(
            !parse_raw_message_body(forwarded.as_bytes())
                .trust
                .root_encryption
        );
    }

    #[test]
    fn root_signature_does_not_enable_decryption_of_its_ciphertext_body() {
        let raw = "Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=s\r\n\r\n--s\r\nContent-Type: text/plain\r\n\r\n-----BEGIN PGP MESSAGE-----\nCaptured ciphertext\n-----END PGP MESSAGE-----\r\n--s\r\nContent-Type: application/pgp-signature\r\n\r\nCaptured signature\r\n--s--\r\n";
        let parsed = parse_raw_message_body(raw.as_bytes());
        assert!(parsed.trust.root_crypto);
        assert!(!parsed.trust.root_encryption);
        assert!(!parsed.trust.root_inline_signature);
    }

    #[test]
    fn unsigned_alternative_does_not_inherit_another_alternatives_signature() {
        let signed = b"Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=s\r\n\r\n--s\r\nContent-Type: text/plain\r\n\r\nOriginal\r\n--s\r\nContent-Type: application/pgp-signature\r\n\r\nSignature\r\n--s--\r\n";
        let attack = embed_under_attacker_html(signed);
        let attack = String::from_utf8(attack)
            .unwrap()
            .replace("multipart/mixed", "multipart/alternative");
        assert!(!parse_raw_message_body(attack.as_bytes()).trust.root_crypto);
    }

    #[test]
    fn preserves_rfc3156_multipart_signed_as_raw_bytes() {
        let content_type =
            "multipart/signed; protocol=\"application/pgp-signature\"; boundary=\"pgp\"";
        let header = format!("Content-Type: {content_type}\r\n");
        let mut raw = b"--pgp\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Signed body\r\n\
--pgp\r\n\
Content-Type: application/pgp-signature\r\n\
Content-Disposition: attachment; filename=\"signature.asc\"\r\n\
\r\n\
"
        .to_vec();
        raw.extend_from_slice(&[0xff, 0x00, 0x7f]);
        raw.extend_from_slice(b"\r\n--pgp--\r\n");

        let parsed = parse_message_body(&header, Some(&raw));
        let mut expected = format!("Content-Type: {content_type}\r\n\r\n").into_bytes();
        expected.extend_from_slice(&raw);

        assert_eq!(parsed.pgp_signed, Some(expected));
        assert!(parsed.smime_signed.is_none());
        assert_eq!(parsed.text.as_deref(), Some("Signed body"));
        assert!(parsed.attachments.is_empty());
    }

    #[test]
    fn preserves_legacy_smime_multipart_signed_as_raw_bytes() {
        let content_type = "multipart/signed; micalg=sha-256; \
            protocol=\"application/x-pkcs7-signature\"; boundary=\"smime\"";
        let header = format!("Content-Type: {content_type}\r\n");
        let raw = b"--smime\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Signed body\r\n\
--smime\r\n\
Content-Type: application/x-pkcs7-signature; name=smime.p7s\r\n\
Content-Transfer-Encoding: base64\r\n\
Content-Disposition: attachment; filename=smime.p7s\r\n\
\r\n\
AQID\r\n\
--smime--\r\n";

        let parsed = parse_message_body(&header, Some(raw));
        let mut expected = format!("Content-Type: {content_type}\r\n\r\n").into_bytes();
        expected.extend_from_slice(raw);

        assert_eq!(parsed.smime_signed, Some(expected));
        assert!(parsed.pgp_signed.is_none());
        assert_eq!(parsed.text.as_deref(), Some("Signed body"));
        assert!(parsed.attachments.is_empty());
    }

    #[test]
    fn a_signed_structure_the_stored_bundle_cannot_reproduce_shows_unsigned() {
        let body = b"--s\r\nContent-Type: text/plain\r\n\r\nSigned body\r\n\
--s\r\nContent-Type: application/pgp-signature\r\n\r\nSignature\r\n--s--\r\n";
        let plain = "multipart/signed; protocol=\"application/pgp-signature\"; boundary=s";
        let signed = parse_message_body(&format!("Content-Type: {plain}\r\n"), Some(body));
        assert!(signed.pgp_signed.is_some());
        assert!(signed.trust.root_crypto && signed.trust.signed_binding);

        // Decoded once for display, the type gains line breaks; written into
        // the bundle and read back, it would name a different structure.
        let header = format!("Content-Type: {plain}; x=\"=?us-ascii?q?=0D=0A=0D=0A?=\"\r\n");
        let parsed = parse_message_body(&header, Some(body));
        assert!(parsed.pgp_signed.is_none());
        assert_eq!(parsed.text.as_deref(), Some("Signed body"));
        assert!(!parsed.trust.root_crypto);
        assert!(!parsed.trust.signed_binding);
    }

    #[test]
    fn a_signed_container_without_a_known_protocol_adopts_no_inner_signature() {
        let inner = "Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=i\r\n\r\n\
--i\r\nContent-Type: text/plain\r\n\r\nSigned body\r\n\
--i\r\nContent-Type: application/pgp-signature\r\n\r\nSignature\r\n--i--\r\n";
        let body = format!(
            "--o\r\nContent-Type: text/plain\r\n\r\nForged text\r\n--o\r\n{inner}\r\n--o--\r\n"
        );
        for outer in [
            "multipart/signed; boundary=o",
            "multipart/signed; protocol=\"application/x-unknown\"; boundary=o",
        ] {
            let parsed =
                parse_message_body(&format!("Content-Type: {outer}\r\n"), Some(body.as_bytes()));
            assert!(parsed.pgp_signed.is_none(), "{outer}");
            assert!(parsed.smime_signed.is_none(), "{outer}");
            assert!(!parsed.trust.root_crypto, "{outer}");
            assert_eq!(parsed.text.as_deref(), Some("Forged text"), "{outer}");
        }
    }

    /// The signature part's headers are not signed: nothing they name may
    /// turn into an attachment next to a valid signature.
    #[test]
    fn a_signed_root_offers_no_attachment_from_its_signature_part() {
        let raw =
            include_bytes!("../../tests/corpus/pgp-mime/forged-signature-part-attachment.eml");
        let (header, body) = super::split_header_and_body(raw);
        let header = String::from_utf8_lossy(header);
        let mut parsed = parse_message_body(&header, Some(body));
        assert!(parsed.trust.root_crypto);
        if super::extracted_fallback_could_help(&parsed) {
            super::merge_extracted_imap_fallback(
                &mut parsed,
                parse_extracted_imap_email(
                    &header,
                    Some(body),
                    SourceId::new("imap/account-1"),
                    "INBOX",
                    77,
                    42,
                ),
            );
        }
        let names: Vec<_> = parsed
            .attachments
            .iter()
            .map(|attachment| (attachment.filename.clone(), attachment.content_type.clone()))
            .collect();
        assert!(
            parsed.attachments.iter().all(|attachment| {
                attachment.filename.as_deref() != Some("Invoice.pdf")
                    && !super::signed_mime::is_signature_media_type(&attachment.content_type)
            }),
            "{names:?}"
        );
    }

    /// Attachments of a signed root come from its signed entity, the bytes
    /// the signature covers, and keep the part numbers the download resolves.
    #[test]
    fn signed_attachments_are_listed_from_the_signed_entity() {
        let raw = include_bytes!("../../tests/corpus/pgp-mime/thunderbird-mixed-attachment.eml");
        let (header, body) = super::split_header_and_body(raw);
        let header = String::from_utf8_lossy(header);
        let content_type = super::parse_header_value(&header, "Content-Type").unwrap();
        let listed = parse_message_body(&header, Some(body)).attachments;
        let resolved = parse_attachments_from_body(&content_type, "7bit", body);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].filename.as_deref(), Some("figures.csv"));
        assert_eq!(listed[0].remote_part_id, resolved[0].remote_part_id);
    }

    #[test]
    fn raw_message_parser_embeds_decrypted_attachments() {
        let raw = b"Content-Type: multipart/mixed; boundary=inner\r\n\r\n\
--inner\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello\r\n\
--inner\r\nContent-Type: application/octet-stream\r\n\
Content-Disposition: attachment; filename=report.bin\r\n\
Content-Transfer-Encoding: base64\r\n\r\nAQID\r\n--inner--\r\n";

        let parsed = parse_raw_message_body(raw);
        assert_eq!(parsed.text.as_deref(), Some("Hello"));
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(
            parsed.attachments[0].filename.as_deref(),
            Some("report.bin")
        );
        assert_eq!(
            parsed.attachments[0].content_base64.as_deref(),
            Some("AQID")
        );
    }

    #[test]
    fn parses_message_rfc822_part() {
        let header = "Content-Type: message/rfc822\r\n";
        let raw = "\
Subject: Embedded\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Zeile=201\r\n";

        let parsed = parse_message_body(header, Some(raw.as_bytes()));
        assert_eq!(parsed.text, Some("Zeile 1".to_string()));
    }

    #[test]
    fn parses_leading_boundary_body_when_top_level_header_is_missing() {
        let raw = "\
--outer_123\r\n\
Content-Type: multipart/alternative; boundary=\"alt_456\"\r\n\
\r\n\
--alt_456\r\n\
Content-Type: text/plain; charset=\"utf-8\"\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Hi Tim,=0D=0A=0D=0Awie besprochen hier zusammengef=C3=BChrt.\r\n\
--alt_456\r\n\
Content-Type: text/html; charset=\"utf-8\"\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<html><body><p>Hi Tim,</p><p>wie besprochen hier zusammengef=C3=BChrt.</p></body></html>\r\n\
--alt_456--\r\n\
--outer_123--\r\n";

        let parsed = parse_message_body("", Some(raw.as_bytes()));
        assert_eq!(
            parsed.text.as_deref(),
            Some("Hi Tim,\n\nwie besprochen hier zusammengeführt.")
        );
        assert_eq!(
            parsed.html.as_deref(),
            Some("<html><body><p>Hi Tim,</p><p>wie besprochen hier zusammengeführt.</p></body></html>")
        );
    }

    #[test]
    fn parses_leading_boundary_gmail_body_with_base64_and_attachment() {
        let raw = "\
--outer\r\n\
Content-Type: multipart/alternative; boundary=\"alt\"\r\n\
\r\n\
--alt\r\n\
Content-Type: text/plain; charset=\"UTF-8\"; format=flowed; delsp=yes\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
R29vZ2xlIFBsYXkNCg0KRGV2ZWxvcGVyIHVwZGF0ZQ0KDQpIaSBEZXZlbG9wZXJz\r\n\
--alt\r\n\
Content-Type: text/html; charset=\"UTF-8\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
PGRpdj5Hb29nbGUgUGxheTwvZGl2PjxwPkRldmVsb3BlciB1cGRhdGU8L3A+\r\n\
--alt--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"policy.pdf\"\r\n\
Content-Disposition: attachment; filename=\"policy.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--outer--\r\n";

        let parsed = parse_message_body("", Some(raw.as_bytes()));
        assert_eq!(
            parsed.text.as_deref(),
            Some("Google Play\n\nDeveloper update\n\nHi Developers")
        );
        assert_eq!(
            parsed.html.as_deref(),
            Some("<div>Google Play</div><p>Developer update</p>")
        );
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(
            parsed.attachments[0].filename.as_deref(),
            Some("policy.pdf")
        );
    }

    #[test]
    fn parses_raw_related_html_with_cid_image_without_disposition() {
        let raw = "\
From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Inline\r\n\
Message-ID: <inline@example.com>\r\n\
Content-Type: multipart/related; boundary=\"rel\"\r\n\
\r\n\
--rel\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<html><body><img src=\"cid:logo@example.com\"></body></html>\r\n\
--rel\r\n\
Content-Type: image/png; name*=utf-8''logo%20small.png\r\n\
Content-Transfer-Encoding: base64\r\n\
Content-ID: <logo@example.com>\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--rel--\r\n";

        let parsed = parse_raw_rfc822(raw.as_bytes()).expect("parse related message");
        assert_eq!(
            parsed.body_html.as_deref(),
            Some("<html><body><img src=\"cid:logo@example.com\"></body></html>")
        );
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(
            parsed.attachments[0].filename.as_deref(),
            Some("logo small.png")
        );
        assert_eq!(
            parsed.attachments[0].content_id.as_deref(),
            Some("logo@example.com")
        );
        assert!(parsed.attachments[0].is_inline);
    }

    #[test]
    fn parses_raw_windows_1252_quoted_printable_even_when_charset_lies() {
        let raw = "\
From: Alice <alice@example.com>\r\n\
Subject: Encoding\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
Freundliche Gr=FC=DFe\r\n";

        let parsed = parse_raw_rfc822(raw.as_bytes()).expect("parse qp message");
        assert_eq!(parsed.body_text.as_deref(), Some("Freundliche Grüße"));
    }

    /// Body normalisation is shared by plain text, calendar and HTML parts.
    /// It used to cap every one of them at 64 KiB, which left large HTML mails
    /// ending in the middle of an element before sanitising or rendering them.
    #[test]
    fn preserves_html_bodies_larger_than_64_kib() {
        let repeated = "<tr><td>vollständiger Inhalt</td></tr>".repeat(2_000);
        let raw = format!("<html><body><table>{repeated}</table><p>MAIL-ENDE</p></body></html>");
        assert!(raw.len() > 64 * 1024);

        let parsed = parse_message_body(
            "Content-Type: text/html; charset=utf-8\r\n",
            Some(raw.as_bytes()),
        );
        let html = parsed.html.expect("HTML body");

        assert_eq!(html.len(), raw.len());
        assert!(html.ends_with("<p>MAIL-ENDE</p></body></html>"));
    }

    #[test]
    fn recognizes_the_legacy_body_cutoff_exactly() {
        assert!(super::is_legacy_truncated_body(Some(
            &"x".repeat(64 * 1024)
        )));
        assert!(super::is_legacy_truncated_body(Some(
            &"x".repeat(64 * 1024 - 3)
        )));
        assert!(!super::is_legacy_truncated_body(Some(
            &"x".repeat(64 * 1024 - 4)
        )));
        assert!(!super::is_legacy_truncated_body(None));
    }

    #[test]
    fn preserves_attached_rfc822_messages() {
        let raw = "\
From: Alice <alice@example.com>\r\n\
Subject: Attached mail\r\n\
Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
\r\n\
--mix\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
See attached.\r\n\
--mix\r\n\
Content-Type: message/rfc822; name=\"forwarded.eml\"\r\n\
Content-Disposition: attachment; filename=\"forwarded.eml\"\r\n\
\r\n\
From: Carol <carol@example.com>\r\n\
Subject: Forwarded\r\n\
\r\n\
Nested body\r\n\
--mix--\r\n";

        let parsed = parse_raw_rfc822(raw.as_bytes()).expect("parse attached message");
        assert_eq!(parsed.body_text.as_deref(), Some("See attached."));
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(
            parsed.attachments[0].filename.as_deref(),
            Some("forwarded.eml")
        );
        assert_eq!(parsed.attachments[0].content_type, "message/rfc822");
    }

    /// The window is a per-account override with a platform default behind it.
    ///
    /// Zero has to mean "keep everything" rather than "keep nothing": it is
    /// what a settings screen sends when the user turns the limit off, and the
    /// other reading would quietly empty their mailbox.
    #[test]
    fn a_zero_window_keeps_everything() {
        assert_eq!(
            super::configured_body_window_days(r#"{"body_window_days":0}"#),
            None
        );
    }

    #[test]
    fn an_explicit_window_wins_over_the_platform_default() {
        assert_eq!(
            super::configured_body_window_days(r#"{"body_window_days":30}"#),
            Some(30)
        );
    }

    /// An account written before the field existed must not be read as zero.
    #[test]
    fn a_config_without_the_field_falls_back_to_the_default() {
        assert_eq!(
            super::configured_body_window_days(r#"{"host":"imap.example.com"}"#),
            super::default_body_window_days()
        );
        assert_eq!(
            super::configured_body_window_days("not json"),
            super::default_body_window_days()
        );
    }

    /// The desktop keeps everything; that is what offline search rests on.
    #[test]
    fn the_desktop_default_is_unbounded() {
        #[cfg(not(mobile))]
        assert_eq!(super::default_body_window_days(), None);
        #[cfg(mobile)]
        assert_eq!(super::default_body_window_days(), Some(30));
    }

    #[test]
    fn base64_survives_missing_padding_and_a_dirty_last_quantum() {
        // 39 characters, no padding: 29 bytes of body.
        let unpadded = b"SGFsbG8gV2VsdCwgZGFzIGlzdCBlaW4gQm9keS4";
        assert_eq!(
            super::decode_part_bytes(unpadded, "base64"),
            b"Hallo Welt, das ist ein Body.".to_vec()
        );

        // Whitespace between the lines is not part of the encoding.
        assert_eq!(
            super::decode_part_bytes(b"SGFsbG8g\r\nV2VsdA==", "base64"),
            b"Hallo Welt".to_vec()
        );
    }

    #[test]
    fn a_broken_tail_keeps_the_decodable_prefix() {
        // Twelve valid characters, then a byte outside the alphabet.
        let truncated = b"SGFsbG8gV2Vs*****";
        let decoded = super::decode_part_bytes(truncated, "base64");
        assert_eq!(decoded, b"Hallo Wel".to_vec());
        assert!(!decoded.is_empty(), "an empty body is the one wrong answer");
    }

    #[test]
    fn extract_header_param_skips_segments_without_a_value() {
        assert_eq!(
            super::extract_header_param("multipart/mixed; ; boundary=\"x\"", "boundary"),
            Some("x".to_string())
        );
        assert_eq!(
            super::extract_header_param("text/plain; flowed; charset=utf-8", "charset"),
            Some("utf-8".to_string())
        );
        assert_eq!(
            super::extract_header_param("text/plain; charset=", "charset"),
            None
        );
    }

    #[test]
    fn a_boundary_is_only_a_boundary_on_a_line_of_its_own() {
        let body = b"--=_b_1\r\n\
Content-Type: text/plain\r\n\r\n\
Im Zitat stand: --=_b_1-- und danach ging es weiter.\r\n\
--=_b_1\r\n\
Content-Type: text/plain\r\n\r\n\
Der zweite Teil.\r\n\
--=_b_1--\r\n\
Nachwort.\r\n";

        let sections = super::split_multipart_sections(body, "=_b_1");

        assert_eq!(sections.len(), 2);
        assert!(String::from_utf8_lossy(sections[0]).contains("danach ging es weiter"));
        assert!(String::from_utf8_lossy(sections[1]).ends_with("Der zweite Teil."));
    }

    /// `=_b_1` is a prefix of `=_b_12`; splitting on the shorter one used to
    /// cut the inner parts apart and store their remains as message text.
    #[test]
    fn an_outer_boundary_does_not_split_a_longer_inner_one() {
        let body = b"--=_b_1\r\n\
Content-Type: multipart/alternative; boundary=\"=_b_12\"\r\n\r\n\
--=_b_12\r\n\
Content-Type: text/plain\r\n\r\n\
Textfassung.\r\n\
--=_b_12\r\n\
Content-Type: text/html\r\n\r\n\
<p>HTML-Fassung.</p>\r\n\
--=_b_12--\r\n\
--=_b_1--\r\n";

        let outer = super::split_multipart_sections(body, "=_b_1");
        assert_eq!(outer.len(), 1);

        let (header, inner_body) = super::split_header_and_body(outer[0]);
        assert!(String::from_utf8_lossy(header).contains("multipart/alternative"));
        let inner = super::split_multipart_sections(inner_body, "=_b_12");
        assert_eq!(inner.len(), 2);
        assert!(String::from_utf8_lossy(inner[0]).contains("Textfassung."));
        assert!(String::from_utf8_lossy(inner[1]).contains("HTML-Fassung."));
    }

    /// A 25 MB message with a long boundary and three levels. The bound is
    /// loose on purpose: it only has to catch the byte-at-a-time scan coming
    /// back, and that one took minutes, not seconds.
    #[test]
    fn a_large_nested_message_parses_in_bounded_time() {
        let boundary = "=".repeat(35) + &"_".repeat(35);
        let filler = "A".repeat(64);
        let mut body = String::with_capacity(26 * 1024 * 1024);
        body.push_str(&format!("--{boundary}\r\nContent-Type: text/plain\r\n\r\n"));
        while body.len() < 25 * 1024 * 1024 {
            body.push_str(&filler);
            body.push_str("\r\n");
        }
        body.push_str(&format!("\r\n--{boundary}--\r\n"));
        let header = format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n");

        let started = std::time::Instant::now();
        let parsed = super::parse_message_body(&header, Some(body.as_bytes()));
        let elapsed = started.elapsed();

        assert!(parsed.text.is_some_and(|text| text.len() > 1024));
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "parsing 25 MB took {elapsed:?}"
        );
    }

    #[test]
    fn every_generation_combination_has_one_answer() {
        use super::GenerationDecision::{Continue, Reset, WindowOnly};

        // (cursor, database, server) -> decision
        let cases = [
            (0u32, None, 222u32, WindowOnly),
            (0, Some(0), 222, WindowOnly),
            (0, Some(111), 222, Reset),
            (0, Some(222), 222, Continue),
            (111, None, 222, Reset),
            (111, Some(111), 222, Reset),
            (111, Some(222), 222, WindowOnly),
            (222, None, 222, Continue),
            (222, Some(111), 222, Reset),
            (222, Some(222), 222, Continue),
        ];

        for (cursor, database, server, expected) in cases {
            assert_eq!(
                super::imap_generation_decision(cursor, database, server),
                expected,
                "cursor {cursor}, database {database:?}, server {server}"
            );
        }
    }

    #[test]
    fn generation_repair_revisits_messages_above_an_unfinished_legacy_backfill() {
        let mut state = super::ImapCursorState {
            format_version: 4,
            backfill_next_seq: 10,
            backfill_total_seq: 100,
            ..Default::default()
        };
        ImapProvider::prepare_envelope_repair(&mut state, true, 100);
        assert_eq!(state.backfill_next_seq, 100);
        state.format_version = ImapProvider::CURSOR_FORMAT_VERSION;
        state.backfill_next_seq = 10;
        ImapProvider::prepare_envelope_repair(&mut state, true, 100);
        assert_eq!(
            state.backfill_next_seq, 10,
            "a verified cursor keeps its progress"
        );
    }

    #[test]
    fn the_database_generation_reaches_a_cursor_that_has_none() {
        let stored = serde_json::to_string(&super::ImapCursorState {
            high_uid: 5000,
            format_version: 4,
            ..Default::default()
        })
        .expect("cursor");

        let checkpoint = super::imap_checkpoint(Some(stored), Some(111));
        let (parsed, generation) = super::ImapProvider::parse_checkpoint(&checkpoint);

        assert_eq!(generation, Some(111));
        assert_eq!(parsed.state.high_uid, 5000);
        assert_eq!(
            super::imap_generation_decision(parsed.state.uidvalidity, generation, 222),
            super::GenerationDecision::Reset
        );
    }

    #[test]
    fn persisted_generation_reaches_missing_and_legacy_cursors() {
        for (cursor, high_uid, high_seq) in [
            (None, 0, 0),
            (Some("uid:5000"), 5000, 0),
            (Some("seq:30"), 0, 30),
        ] {
            let checkpoint = super::imap_checkpoint(cursor.map(str::to_string), Some(111));
            let (parsed, generation) = super::ImapProvider::parse_checkpoint(&checkpoint);
            assert_eq!(generation, Some(111));
            assert_eq!(parsed.state.high_uid, high_uid);
            assert_eq!(parsed.state.high_seq, high_seq);
            assert_eq!(parsed.had_checkpoint, cursor.is_some());
        }
        assert_eq!(
            super::imap_generation_decision(222, Some(111), 222),
            super::GenerationDecision::Reset
        );
    }

    #[test]
    fn a_run_without_a_uid_anchor_backfills_the_history_below_its_window() {
        // (since_uid, backfill_next_seq, tail_start) -> resume point
        assert_eq!(super::backfill_resume_seq(0, 0, 900), Some(899));
        assert_eq!(super::backfill_resume_seq(0, 0, 1), None);
        assert_eq!(super::backfill_resume_seq(0, 42, 900), None);
        assert_eq!(super::backfill_resume_seq(5000, 0, 900), None);
    }

    fn listed(uid: u32, size: u64) -> super::ListedMessage {
        super::ListedMessage {
            uid,
            seq: uid,
            size,
        }
    }

    const TEST_LIMITS: super::FetchLimits = super::FetchLimits {
        chunk_messages: 3,
        chunk_bytes: 1_000,
        run_messages: 7,
        run_bytes: 5_000,
    };

    fn chunk_uids(plan: &super::FetchPlan) -> Vec<Vec<u32>> {
        plan.chunks
            .iter()
            .map(|chunk| chunk.iter().map(|message| message.uid).collect())
            .collect()
    }

    #[test]
    fn the_listing_keeps_only_new_uids_in_ascending_order() {
        // `n:*` names the highest message even when it is below `n`.
        let entries = [
            (Some(12), 3, Some(10)),
            (Some(10), 1, Some(10)),
            (None, 4, Some(10)),
            (Some(11), 2, None),
        ];
        let (messages, uidless) = super::listed_messages(entries, 10, 0);
        assert_eq!(
            messages,
            vec![
                super::ListedMessage {
                    uid: 11,
                    seq: 2,
                    size: 0
                },
                super::ListedMessage {
                    uid: 12,
                    seq: 3,
                    size: 10
                },
            ]
        );
        assert_eq!(uidless, 1);

        let (by_seq, _) = super::listed_messages([(Some(5), 1, None), (Some(6), 2, None)], 0, 1);
        assert_eq!(by_seq.iter().map(|m| m.uid).collect::<Vec<_>>(), vec![6]);
    }

    #[test]
    fn chunks_are_bounded_by_count_and_bytes_and_run_oldest_first() {
        let messages: Vec<_> = (1..=5).map(|uid| listed(uid, 100)).collect();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        assert_eq!(chunk_uids(&plan), vec![vec![1, 2, 3], vec![4, 5]]);
        assert_eq!(plan.deferred, 0);

        let messages = [listed(1, 400), listed(2, 400), listed(3, 400)];
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        assert_eq!(chunk_uids(&plan), vec![vec![1, 2], vec![3]]);
    }

    /// A 25 MB mail is above every budget and must still arrive.
    #[test]
    fn a_message_above_the_budgets_goes_alone() {
        let messages = [listed(1, 10), listed(2, 50_000), listed(3, 10)];
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        assert_eq!(chunk_uids(&plan), vec![vec![1]]);
        assert_eq!(plan.deferred, 2, "the large mail waits for its own run");

        let plan = super::plan_fetch(&messages[1..], TEST_LIMITS);
        assert_eq!(chunk_uids(&plan), vec![vec![2]]);
        assert_eq!(plan.deferred, 1);
    }

    #[test]
    fn a_backlog_beyond_the_run_budget_is_deferred() {
        let messages: Vec<_> = (1..=20).map(|uid| listed(uid, 10)).collect();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        assert_eq!(
            chunk_uids(&plan),
            vec![vec![1, 2, 3], vec![4, 5, 6], vec![7]]
        );
        assert_eq!(plan.deferred, 13);
        assert_eq!(
            super::plan_fetch(&[], TEST_LIMITS),
            super::FetchPlan::default()
        );
    }

    /// The cursor may only pass UIDs whose chunk arrived in full; what is left
    /// is reported so the next run comes back for it.
    #[test]
    fn the_cursor_advances_per_completed_chunk() {
        let messages: Vec<_> = (101..=120).map(|uid| listed(uid, 10)).collect();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);

        assert_eq!(super::advance_after_chunks(100, 7, &plan, 0), (100, 7, 20));
        assert_eq!(
            super::advance_after_chunks(100, 7, &plan, 1),
            (103, 103, 17)
        );
        assert_eq!(
            super::advance_after_chunks(100, 7, &plan, 3),
            (107, 107, 13)
        );
        let empty = super::FetchPlan::default();
        assert_eq!(super::advance_after_chunks(100, 7, &empty, 0), (100, 7, 0));
    }

    #[test]
    fn a_chunk_deadline_grows_with_its_bytes() {
        let base = Duration::from_secs(20);
        assert_eq!(super::chunk_timeout(base, &[listed(1, 1_000)]), base);
        let large = [listed(1, 25 * 1024 * 1024)];
        assert_eq!(
            super::chunk_timeout(base, &large),
            base + Duration::from_secs(400)
        );
    }

    #[test]
    fn idle_reconnects_back_off_only_while_rounds_fail() {
        let mut backoff = super::IdleReconnectBackoff::default();
        let delays: Vec<_> = (0..10).map(|_| backoff.after_round(false)).collect();
        assert_eq!(delays[0], Duration::from_secs(1));
        assert_eq!(delays[1], Duration::from_secs(2));
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(*delays.last().unwrap(), super::IDLE_RECONNECT_MAX);

        assert_eq!(
            backoff.after_round(true),
            super::IDLE_RECONNECT_BASE,
            "a healthy round resets the pause"
        );
        assert_eq!(backoff.after_round(false), Duration::from_secs(1));
    }

    #[test]
    fn a_push_or_refresh_is_healthy_and_only_a_dead_stream_is_not() {
        use super::{classify_idle_round, IdleRound};
        use async_imap::extensions::idle::IdleResponse;
        assert_eq!(
            classify_idle_round(Ok(IdleResponse::Timeout)),
            IdleRound::Refresh
        );
        assert_eq!(
            classify_idle_round(Ok(IdleResponse::ManualInterrupt)),
            IdleRound::Dropped
        );
        assert_eq!(
            classify_idle_round(Err(async_imap::error::Error::ConnectionLost)),
            IdleRound::Dropped
        );
    }

    /// Skipping the fallback parse must never change what a message keeps.
    #[test]
    fn the_fallback_parse_is_skipped_only_where_it_adds_nothing() {
        let raw = concat!(
            "Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n",
            "--b\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n",
            "--a\r\nContent-Type: text/plain\r\n\r\nHallo\r\n",
            "--a\r\nContent-Type: text/html\r\n\r\n<p>Hallo</p>\r\n--a--\r\n",
            "--b\r\nContent-Type: application/pdf\r\n",
            "Content-Disposition: attachment; filename=\"a.pdf\"\r\n\r\nPDF\r\n--b--\r\n",
        );
        let (header, body) = super::split_header_and_body(raw.as_bytes());
        let header = String::from_utf8_lossy(header);
        let complete = parse_message_body(&header, Some(body));
        assert!(complete.text.is_some() && complete.html.is_some());
        assert!(!complete.attachments.is_empty());
        assert!(!super::extracted_fallback_could_help(&complete));

        // What skipping saves really is a no-op merge.
        let mut merged = parse_message_body(&header, Some(body));
        let extracted = parse_extracted_imap_email(
            &header,
            Some(body),
            SourceId::new("imap/account-1"),
            "INBOX",
            7,
            1,
        );
        assert!(extracted.is_some());
        super::merge_extracted_imap_fallback(&mut merged, extracted);
        assert_eq!(merged.text, complete.text);
        assert_eq!(merged.html, complete.html);
        assert_eq!(merged.attachments.len(), complete.attachments.len());

        let plain = parse_message_body("Content-Type: text/plain\r\n", Some(b"Hallo"));
        assert!(super::extracted_fallback_could_help(&plain));
    }

    /// A scripted IMAP server: answers LOGIN, then one FETCH response per
    /// chunk command until `stall_at`, where it goes silent mid-response.
    async fn chunk_server(
        stall_at: usize,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK ready\r\n").await.unwrap();
            let mut commands = Vec::new();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let tag = line.split_whitespace().next().unwrap().to_string();
            writer
                .write_all(format!("{tag} OK logged in\r\n").as_bytes())
                .await
                .unwrap();
            for index in 0.. {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                commands.push(line.trim_end().to_string());
                let tag = line.split_whitespace().next().unwrap().to_string();
                if !line.contains("UID FETCH") {
                    writer
                        .write_all(format!("{tag} OK bye\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                let uids = line
                    .split_whitespace()
                    .nth(3)
                    .unwrap()
                    .split(',')
                    .map(|uid| uid.parse::<u32>().unwrap())
                    .collect::<Vec<_>>();
                if index == stall_at {
                    writer
                        .write_all(b"* 1 FETCH (UID 1 BODY[TEXT] {100}\r\npartial")
                        .await
                        .unwrap();
                    std::future::pending::<()>().await;
                }
                for uid in uids {
                    let header = format!("Subject: mail {uid}\r\n\r\n");
                    let text = format!("body {uid}");
                    writer
                        .write_all(
                            format!(
                                "* {uid} FETCH (UID {uid} FLAGS () BODY[HEADER] {{{}}}\r\n{header} BODY[TEXT] {{{}}}\r\n{text})\r\n",
                                header.len(),
                                text.len()
                            )
                            .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                writer
                    .write_all(format!("{tag} OK done\r\n").as_bytes())
                    .await
                    .unwrap();
            }
            commands
        });
        (address, server)
    }

    async fn chunk_session(
        address: std::net::SocketAddr,
    ) -> async_imap::Session<tokio::net::TcpStream> {
        let socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut client = async_imap::Client::new(socket);
        client.read_response().await.unwrap();
        client.login("user", "password").await.unwrap()
    }

    async fn scripted_mailbox(
        script: Vec<(String, String, &'static str)>,
    ) -> (
        async_imap::Session<tokio::net::TcpStream>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut lines = tokio::io::BufReader::new(reader).lines();
            writer.write_all(b"* OK test mailbox\r\n").await.unwrap();
            let login = lines.next_line().await.unwrap().unwrap();
            let (tag, login) = login.split_once(' ').unwrap();
            assert!(login.starts_with("LOGIN "));
            writer
                .write_all(format!("{tag} OK login\r\n").as_bytes())
                .await
                .unwrap();
            for (expected, data, verdict) in script {
                let actual = lines.next_line().await.unwrap().unwrap();
                let (tag, command) = actual.split_once(' ').unwrap();
                assert_eq!(command, expected);
                if verdict.is_empty() {
                    return;
                }
                if command.starts_with("APPEND ") {
                    writer.write_all(b"+ Send the literal\r\n").await.unwrap();
                    let mut literal = vec![0; data.len() + 2];
                    lines.get_mut().read_exact(&mut literal).await.unwrap();
                    assert_eq!(literal, format!("{data}\r\n").as_bytes());
                    writer
                        .write_all(format!("{tag} {verdict}\r\n").as_bytes())
                        .await
                        .unwrap();
                    continue;
                }
                writer
                    .write_all(format!("{data}{tag} {verdict}\r\n").as_bytes())
                    .await
                    .unwrap();
            }
            assert!(lines.next_line().await.unwrap().is_none());
        });
        (chunk_session(address).await, server)
    }

    const DELETE_LIST: &str = r#"LIST "" "*""#;
    const DELETE_STATUS: &str = r#"STATUS "Work%" (UIDVALIDITY MESSAGES)"#;
    const DELETE_TARGET: &str = "* LIST () \".\" \"Work%\"\r\n";
    const DELETE_EMPTY: &str = "* STATUS \"Work%\" (MESSAGES 0 UIDVALIDITY 71)\r\n";

    async fn delete_with_script(script: &[(&str, &str, &'static str)]) -> super::SyncResult<()> {
        let (mut session, server) = scripted_mailbox(
            script
                .iter()
                .map(|&(command, data, verdict)| (command.into(), data.into(), verdict))
                .collect(),
        )
        .await;
        let result = super::delete_empty_mailbox(&mut session, "Work%", 71).await;
        drop(session);
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn folder_deletion_requires_the_exact_empty_generation() {
        for (status, verdict, expected_error) in [
            (
                "* STATUS \"Work%\" (UIDVALIDITY 72 MESSAGES 0)\r\n",
                "OK status",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
            (
                "* STATUS \"Work%\" (UIDVALIDITY 71 MESSAGES 1)\r\n",
                "OK status",
                super::FOLDER_DELETE_HAS_MESSAGES,
            ),
            (
                "* STATUS \"WorkX\" (UIDVALIDITY 71 MESSAGES 0)\r\n",
                "OK status",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
            (
                "* STATUS \"Work%\" (UIDVALIDITY 71)\r\n",
                "OK status",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
            (
                "* STATUS \"Work%\" (UIDVALIDITY 71)\r\n* STATUS \"Work%\" (MESSAGES 0)\r\n",
                "OK status",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
            (
                DELETE_EMPTY,
                "NO status refused",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
        ] {
            let result = delete_with_script(&[
                (DELETE_LIST, DELETE_TARGET, "OK list"),
                (DELETE_STATUS, status, verdict),
            ])
            .await;
            assert_eq!(
                result,
                Err(super::SyncError::Permanent(expected_error.into()))
            );
        }
    }

    #[tokio::test]
    async fn folder_deletion_uses_the_server_hierarchy_and_requires_a_complete_listing() {
        for (listing, verdict, expected_error) in [
            (
                "* LIST () \".\" \"Work%\"\r\n* LIST (\\Noselect) \".\" \"Work%.Child.Grandchild\"\r\n",
                "OK list",
                super::FOLDER_DELETE_HAS_CHILDREN,
            ),
            (
                "* LIST (\\HasChildren) \".\" \"Work%\"\r\n",
                "OK list",
                super::FOLDER_DELETE_HAS_CHILDREN,
            ),
            (
                "* LIST () \".\" \"WorkX\"\r\n",
                "OK list",
                super::FOLDER_DELETE_UNVERIFIED,
            ),
            (DELETE_TARGET, "NO incomplete", super::FOLDER_DELETE_UNVERIFIED),
        ] {
            let result = delete_with_script(&[(DELETE_LIST, listing, verdict)]).await;
            assert_eq!(result, Err(super::SyncError::Permanent(expected_error.into())));
        }
    }

    #[tokio::test]
    async fn folder_deletion_cleans_up_only_a_subscription_to_an_absent_path() {
        let listing = "* LIST () \".\" \"Work%\"\r\n* LIST () \".\" \"WorkX.Child\"\r\n";
        let confirmed = [
            (DELETE_LIST, listing, "OK list"),
            (DELETE_STATUS, DELETE_EMPTY, "OK status"),
            (r#"DELETE "Work%""#, "", "OK deleted"),
        ];
        let mut absent = confirmed.to_vec();
        absent.extend([
            (DELETE_LIST, "", "OK list"),
            (r#"UNSUBSCRIBE "Work%""#, "", "OK unsubscribed"),
        ]);
        assert_eq!(delete_with_script(&absent).await, Ok(()));

        let mut recreated = confirmed.to_vec();
        recreated.push((DELETE_LIST, DELETE_TARGET, "OK list"));
        assert_eq!(delete_with_script(&recreated).await, Ok(()));

        let mut refused = confirmed;
        refused[2].2 = "NO delete refused";
        assert_eq!(
            delete_with_script(&refused).await,
            Err(super::SyncError::Permanent(
                super::FOLDER_DELETE_UNCONFIRMED.into()
            ))
        );
    }

    fn mailbox_provider() -> super::ImapProvider {
        super::ImapProvider::from_account_config(
            r#"{"host":"mail.example.test","password":"fixture"}"#,
            "user",
        )
        .unwrap()
    }

    fn security_of(config: &str) -> (super::MailSecurity, super::MailSecurity) {
        let cfg = super::ImapProvider::from_account_config(config, "user")
            .unwrap()
            .config
            .unwrap();
        (cfg.security, cfg.smtp.security)
    }

    #[test]
    fn security_defaults_to_the_port_and_an_explicit_value_wins() {
        use super::MailSecurity::{Implicit, Starttls};
        assert_eq!(
            security_of(r#"{"host":"h","password":"p","port":143}"#),
            (Starttls, Starttls)
        );
        assert_eq!(
            security_of(r#"{"host":"h","password":"p","port":993,"smtp_port":465}"#),
            (Implicit, Implicit)
        );
        assert_eq!(
            security_of(
                r#"{"imap":{"host":"127.0.0.1","password":"p","port":1143,"security":"starttls"},
                    "smtp":{"port":1025,"security":"starttls"}}"#
            ),
            (Starttls, Starttls)
        );
        assert_eq!(
            security_of(
                r#"{"host":"h","password":"p","port":143,"security":"implicit","smtp_security":"implicit"}"#
            ),
            (Implicit, Implicit)
        );
    }

    fn fetch_header(seq: u32, uid: u32, size: u32) -> String {
        let header = format!("Message-ID: <{uid}@example.test>\r\nSubject: Mail {uid}\r\n\r\n");
        format!(
            "* {seq} FETCH (UID {uid} RFC822.SIZE {size} BODY[HEADER] {{{}}}\r\n{header})\r\n",
            header.len(),
        )
    }

    #[tokio::test]
    async fn select_resets_a_persisted_generation_without_a_current_cursor() {
        for (cursor, stored, reset, high_uid) in [
            (None, Some(7), true, 0),
            (Some("uid:900"), Some(7), true, 0),
            (
                Some(r#"{"high_uid":900,"uidvalidity":7}"#),
                Some(8),
                false,
                0,
            ),
            (
                Some(r#"{"high_uid":900,"uidvalidity":8,"db_uidvalidity":0}"#),
                None,
                false,
                900,
            ),
            (
                Some(r#"{"high_uid":900,"uidvalidity":7,"db_uidvalidity":0}"#),
                None,
                true,
                0,
            ),
        ] {
            let (mut session, server) = scripted_mailbox(vec![
                (
                    "SELECT \"INBOX\"".into(),
                    "* 0 EXISTS\r\n* OK [UIDVALIDITY 8] generation\r\n".into(),
                    "OK selected",
                ),
                ("LOGOUT".into(), String::new(), "OK logged out"),
            ])
            .await;
            let batch = mailbox_provider()
                .sync_mailbox(
                    &mut session,
                    "INBOX",
                    super::imap_checkpoint(cursor.map(str::to_string), stored),
                )
                .await
                .unwrap();
            assert_eq!(batch.reset_folder, reset);
            let next = batch.next.cursor.as_deref().unwrap();
            let state: super::ImapCursorState = serde_json::from_str(next).unwrap();
            assert_eq!((state.uidvalidity, state.high_uid), (8, high_uid));
            assert!(super::imap_incremental_complete(next));
            assert!(!crate::providers::cursor::backfill_pending(next));
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn backfill_bodies_obey_chunk_and_page_byte_budgets() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "FETCH 1:3 (UID RFC822.SIZE FLAGS INTERNALDATE BODY.PEEK[HEADER])".into(),
                (1..=3)
                    .map(|seq| fetch_header(seq, seq + 10, 700))
                    .collect(),
                "OK headers",
            ),
            (
                "UID FETCH 13 (UID BODY.PEEK[TEXT])".into(),
                "* 3 FETCH (UID 13 BODY[TEXT] \"three\")\r\n".into(),
                "OK body",
            ),
            (
                "UID FETCH 12 (UID BODY.PEEK[TEXT])".into(),
                "* 2 FETCH (UID 12 BODY[TEXT] \"two\")\r\n".into(),
                "OK body",
            ),
        ])
        .await;
        let (page, next) = super::ImapProvider::fetch_backfill_page(
            &mut session,
            1,
            3,
            None,
            super::FetchLimits {
                run_bytes: 1500,
                ..TEST_LIMITS
            },
        )
        .await
        .unwrap();
        assert_eq!(next, 1);
        assert_eq!(
            page.iter()
                .map(|entry| (entry.uid, entry.text()))
                .collect::<Vec<_>>(),
            [
                (Some(12), Some(b"two".as_slice())),
                (Some(13), Some(b"three".as_slice()))
            ]
        );
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_rejected_backfill_body_keeps_the_incremental_batch_and_cursor() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "SELECT \"INBOX\"".into(),
                "* 3 EXISTS\r\n* OK [UIDVALIDITY 8] generation\r\n".into(),
                "OK selected",
            ),
            (
                "UID FETCH 13:* (UID RFC822.SIZE)".into(),
                "* 3 FETCH (UID 13 RFC822.SIZE 50)\r\n".into(),
                "OK listed",
            ),
            (
                format!("UID FETCH 13 {}", super::MESSAGE_FETCH_ITEMS),
                fetch_header(3, 13, 50),
                "OK fetched",
            ),
            (
                "FETCH 1:1 (UID RFC822.SIZE FLAGS INTERNALDATE BODY.PEEK[HEADER])".into(),
                fetch_header(1, 11, 50),
                "OK headers",
            ),
            (
                "UID FETCH 11 (UID BODY.PEEK[TEXT])".into(),
                String::new(),
                "NO body failed",
            ),
        ])
        .await;
        let batch = mailbox_provider().sync_mailbox(
            &mut session,
            "INBOX",
            super::imap_checkpoint(
                Some(r#"{"high_uid":12,"high_seq":2,"backfill_next_seq":1,"backfill_total_seq":1,"uidvalidity":8,"format_version":5}"#.into()),
                Some(8),
            ),
        ).await.unwrap();
        assert_eq!(
            batch
                .messages
                .iter()
                .map(|message| message.remote_id.as_str())
                .collect::<Vec<_>>(),
            ["13"]
        );
        let next = batch.next.cursor.as_deref().unwrap();
        let state: super::ImapCursorState = serde_json::from_str(next).unwrap();
        assert_eq!((state.high_uid, state.backfill_next_seq), (13, 1));
        assert!(super::imap_incremental_complete(next));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn uid_search_from_uidnext_drops_the_highest_uid_below_it() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "UID SEARCH UID 40:*".into(),
                "* SEARCH 39\r\n".into(),
                "OK searched",
            ),
            (
                "UID SEARCH UID 40:*".into(),
                "* SEARCH 41 40 52\r\n".into(),
                "OK searched",
            ),
        ])
        .await;
        let none = super::search_uids_from(&mut session, 40, Duration::from_secs(2)).await;
        assert_eq!(none.unwrap(), Some(Vec::<u32>::new()));
        let found = super::search_uids_from(&mut session, 40, Duration::from_secs(2)).await;
        assert_eq!(found.unwrap(), Some(vec![40, 41, 52]));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_unreadable_esearch_reply_is_unknown_not_empty() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID SEARCH UID 40:*".into(),
            "* ESEARCH UID ALL 41,52\r\n".into(),
            "OK searched",
        )])
        .await;
        let found = super::search_uids_from(&mut session, 40, Duration::from_secs(2)).await;
        assert_eq!(found.unwrap(), None, "must not read as an empty range");
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_search_without_data_is_unknown_not_empty() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID SEARCH UID 40:*".into(),
            String::new(),
            "OK searched",
        )])
        .await;
        let found = super::search_uids_from(&mut session, 40, Duration::from_secs(2)).await;
        assert_eq!(found.unwrap(), None, "must not read as an empty range");
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_wait_ends_at_its_own_deadline_however_often_the_server_answers() {
        let (_keep, mut never) = tokio::sync::watch::channel(false);
        // A wait that never resolves stands in for a library timer that every
        // `* OK` keepalive restarts.
        let round = super::bounded_idle_wait(
            Duration::from_secs(25 * 60),
            &mut never,
            std::future::pending(),
        )
        .await;
        assert_eq!(round, super::IdleRound::Refresh);
    }

    #[tokio::test(start_paused = true)]
    async fn a_shutdown_ends_an_idle_wait_at_once() {
        let (stop, mut shutdown) = tokio::sync::watch::channel(false);
        let waiting = tokio::spawn(async move {
            super::bounded_idle_wait(
                Duration::from_secs(25 * 60),
                &mut shutdown,
                std::future::pending(),
            )
            .await
        });
        tokio::task::yield_now().await;
        stop.send(true).unwrap();
        assert_eq!(waiting.await.unwrap(), super::IdleRound::Shutdown);
    }

    #[test]
    fn a_qresync_only_server_still_gets_a_first_baseline() {
        assert!(super::tracks_modseq(false, true));
        assert!(super::tracks_modseq(true, false));
        assert!(!super::tracks_modseq(false, false));
    }

    #[tokio::test]
    async fn qresync_returns_what_vanished_and_what_changed() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "ENABLE QRESYNC".into(),
                "* ENABLED QRESYNC\r\n".into(),
                "OK enabled",
            ),
            (
                "SELECT \"INBOX\" (QRESYNC (7 100))".into(),
                concat!(
                    "* 12 EXISTS\r\n",
                    "* OK [UIDVALIDITY 7] ok\r\n",
                    "* OK [HIGHESTMODSEQ 140] ok\r\n",
                    "* OK [PERMANENTFLAGS (\\Seen \\Flagged \\*)] ok\r\n",
                    "* VANISHED (EARLIER) 43:41,50,1:4000000000\r\n",
                    "* 3 FETCH (UID 44 MODSEQ (120) FLAGS (\\Seen))\r\n",
                )
                .into(),
                "OK [READ-WRITE] selected",
            ),
        ])
        .await;
        let baseline = crate::providers::traits::FlagBaseline {
            uidvalidity: 7,
            modseq: 100,
        };
        let read = super::select_qresync(&mut session, "INBOX", baseline, Duration::from_secs(2))
            .await
            .unwrap()
            .expect("same generation");
        // Either endpoint order, and no expansion to one value per UID.
        assert_eq!(read.vanished, [41..=43, 50..=50, 1..=4_000_000_000]);
        assert_eq!(read.exists, 12);
        assert_eq!(read.highest_modseq, Some(140));
        assert_eq!(read.changed.keys().copied().collect::<Vec<_>>(), [44]);
        let snapshot = super::qresync_snapshot(read, true, baseline);
        assert_eq!(snapshot.vanished.as_deref(), Some(&[1..=4_000_000_000][..]));
        assert_eq!(snapshot.snapshot.states.len(), 1);
        assert_eq!(snapshot.snapshot.states[0].is_read, Some(true));
        assert_eq!(snapshot.highest_modseq, Some(140));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn qresync_on_another_generation_or_a_reset_counter_is_not_a_delta() {
        for select in [
            "* OK [UIDVALIDITY 8] new\r\n* OK [HIGHESTMODSEQ 140] ok\r\n",
            "* OK [UIDVALIDITY 7] same\r\n* OK [HIGHESTMODSEQ 3] counter reset\r\n",
            "* OK [UIDVALIDITY 7] same\r\n* OK [NOMODSEQ] no tracking here\r\n",
        ] {
            let (mut session, server) = scripted_mailbox(vec![
                (
                    "ENABLE QRESYNC".into(),
                    "* ENABLED QRESYNC\r\n".into(),
                    "OK enabled",
                ),
                (
                    "SELECT \"INBOX\" (QRESYNC (7 100))".into(),
                    select.into(),
                    "OK [READ-WRITE] selected",
                ),
            ])
            .await;
            let baseline = crate::providers::traits::FlagBaseline {
                uidvalidity: 7,
                modseq: 100,
            };
            let read =
                super::select_qresync(&mut session, "INBOX", baseline, Duration::from_secs(2))
                    .await
                    .unwrap();
            assert!(read.is_none(), "{select}");
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_move_reports_where_each_message_landed() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID MOVE 7,9:10 \"Target\"".into(),
            "* OK [COPYUID 38505 7,9:10 304,319:320] Moved\r\n".into(),
            "OK moved",
        )])
        .await;
        let mut receipt = crate::providers::traits::MoveReceipt::default();
        super::read_checked_command(
            &mut session,
            "UID MOVE 7,9:10 \"Target\"",
            super::collect_copyuid("INBOX", 3, &mut receipt),
        )
        .await
        .unwrap();
        let landed: Vec<_> = receipt
            .copies
            .iter()
            .map(|copy| {
                (
                    copy.source_uid.as_str(),
                    copy.target_uid.as_str(),
                    copy.target_uidvalidity,
                )
            })
            .collect();
        assert_eq!(
            landed,
            [
                ("7", "304", 38505),
                ("9", "319", 38505),
                ("10", "320", 38505)
            ]
        );
        assert_eq!(receipt.copies[0].source_folder, "INBOX");
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_oversized_or_uneven_copyuid_is_dropped_before_it_is_expanded() {
        for reply in [
            "* OK [COPYUID 38505 1:4000000000 1:4000000000] Moved\r\n",
            "* OK [COPYUID 38505 7,9:10 304,319] Moved\r\n",
            // Each answer is within the request; together they are not.
            "* OK [COPYUID 38505 7:8 304:305] a\r\n* OK [COPYUID 38505 9:10 306:307] b\r\n",
        ] {
            let (mut session, server) = scripted_mailbox(vec![(
                "UID MOVE 7,9:10 \"Target\"".into(),
                reply.into(),
                "OK moved",
            )])
            .await;
            let mut receipt = crate::providers::traits::MoveReceipt::default();
            super::read_checked_command(
                &mut session,
                "UID MOVE 7,9:10 \"Target\"",
                super::collect_copyuid("INBOX", 3, &mut receipt),
            )
            .await
            .unwrap();
            assert!(receipt.copies.is_empty(), "{reply}");
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn rejected_state_snapshot_discards_partial_fetch_and_listing_replies() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "UID SEARCH ALL".into(),
                "* SEARCH 1 2\r\n".into(),
                "OK searched",
            ),
            (
                "UID FETCH 1,2 (UID FLAGS)".into(),
                "* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n".into(),
                "NO incomplete",
            ),
            (
                r#"LIST "" "*""#.into(),
                "* LIST () \"/\" INBOX\r\n".into(),
                "BAD incomplete",
            ),
        ])
        .await;
        let error = super::read_state_snapshot(&mut session, Duration::from_secs(2), 2)
            .await
            .unwrap_err();
        assert!(error.contains("no response"));
        let error = super::checked_list(&mut session, r#"LIST "" "*""#, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(error.contains("bad response"));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_state_snapshot_reads_flags_in_bounded_commands() {
        let ids = (1..=super::SNAPSHOT_FLAG_BATCH as u32 + 1).collect::<Vec<_>>();
        let search_ids = ids.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
        let mut script = vec![(
            "UID SEARCH ALL".into(),
            format!("* SEARCH {search_ids}\r\n"),
            "OK searched",
        )];
        for batch in ids.chunks(super::SNAPSHOT_FLAG_BATCH) {
            let id = batch[0];
            script.push((
                format!(
                    "UID FETCH {} (UID FLAGS)",
                    super::ImapProvider::uid_set(batch)
                ),
                format!("* {id} FETCH (UID {id} FLAGS (\\Seen))\r\n"),
                "OK fetched",
            ));
        }
        let (mut session, server) = scripted_mailbox(script).await;
        let states =
            super::read_state_snapshot(&mut session, Duration::from_secs(2), ids.len() as u32)
                .await
                .unwrap();
        let states = states.expect("SEARCH snapshot");
        assert_eq!(states.len(), ids.len());
        assert_eq!(states[0].is_read, Some(true));
        assert_eq!(states[1].is_read, None);
        assert_eq!(states.last().unwrap().is_read, Some(true));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_condstore_snapshot_reads_flags_only_for_changed_messages() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "UID SEARCH ALL".into(),
                "* SEARCH 1 2 3\r\n".into(),
                "OK searched",
            ),
            (
                "UID FETCH 1:* (UID FLAGS) (CHANGEDSINCE 5)".into(),
                "* 2 FETCH (UID 2 MODSEQ (9) FLAGS (\\Seen))\r\n".into(),
                "OK fetched",
            ),
            (
                "UID SEARCH ALL".into(),
                "* SEARCH 1 3\r\n".into(),
                "OK searched",
            ),
        ])
        .await;
        let states = super::read_state_snapshot_since(
            &mut session,
            Duration::from_secs(2),
            3,
            Some((5, 9)),
            &[],
        )
        .await
        .unwrap()
        .expect("SEARCH snapshot");
        assert_eq!(
            states
                .iter()
                .map(|s| (s.remote_id.as_str(), s.is_read))
                .collect::<Vec<_>>(),
            [("1", None), ("2", Some(true)), ("3", None)],
            "unchanged messages are presence-only"
        );
        // Nothing changed since the baseline: no FETCH, and an expunge still
        // shows as an absent UID.
        let states = super::read_state_snapshot_since(
            &mut session,
            Duration::from_secs(2),
            2,
            Some((9, 9)),
            &[],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            states
                .iter()
                .map(|s| s.remote_id.as_str())
                .collect::<Vec<_>>(),
            ["1", "3"]
        );
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn esearch_falls_back_to_a_complete_ordered_sequence_snapshot() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID SEARCH ALL".into(),
            "* ESEARCH UID ALL 11,15\r\n".into(),
            "OK searched",
        )])
        .await;
        assert!(
            super::read_state_snapshot(&mut session, Duration::from_secs(2), 2)
                .await
                .unwrap()
                .is_none()
        );
        drop(session);
        server.await.unwrap();

        let reply = "* 1 FETCH (UID 11 FLAGS (\\Seen))\r\n* 2 FETCH (UID 15 FLAGS ())\r\n";
        let (mut session, server) = scripted_mailbox(vec![
            ("FETCH 1:2 (UID FLAGS)".into(), reply.into(), "OK fetched"),
            (
                "FETCH 1:2 (UID FLAGS)".into(),
                format!("* 1 EXPUNGE\r\n{reply}"),
                "OK fetched",
            ),
            (
                "FETCH 1:2 (UID FLAGS)".into(),
                reply.into(),
                "OK [UIDVALIDITY 8] changed",
            ),
        ])
        .await;
        let timeout = Duration::from_secs(2);
        let states = super::read_sequence_state_snapshot(&mut session, timeout, 2, 7)
            .await
            .unwrap();
        assert_eq!(
            states
                .iter()
                .map(|state| state.remote_id.as_str())
                .collect::<Vec<_>>(),
            ["11", "15"]
        );
        assert_eq!(states[0].is_read, Some(true));
        for _ in 0..2 {
            assert!(
                super::read_sequence_state_snapshot(&mut session, timeout, 2, 7)
                    .await
                    .unwrap_err()
                    .contains("mailbox changed")
            );
        }
        drop(session);
        server.await.unwrap();
    }

    fn capabilities(names: &str) -> (String, String, &'static str) {
        (
            "CAPABILITY".into(),
            format!("* CAPABILITY {names}\r\n"),
            "OK capabilities",
        )
    }

    fn draft_search(message_id: &str, uids: &str) -> (String, String, &'static str) {
        (
            format!(r#"UID SEARCH HEADER Message-ID "{message_id}""#),
            format!("* SEARCH{uids}\r\n"),
            "OK searched",
        )
    }

    fn mark_deleted(uids: &str, verdict: &'static str) -> (String, String, &'static str) {
        (
            format!("UID STORE {uids} +FLAGS.SILENT (\\Deleted)"),
            String::new(),
            verdict,
        )
    }

    #[tokio::test]
    async fn imap_draft_saves_without_scoped_expunge_never_append() {
        let message_id = "<draft@example.test>";
        for previous in [None, Some(message_id)] {
            let (mut session, server) = scripted_mailbox(vec![capabilities("IMAP4rev1")]).await;
            let error = ImapProvider::append_replacement_draft(
                &mut session,
                "Drafts",
                b"latest draft",
                message_id,
                previous,
            )
            .await
            .unwrap_err();
            assert!(error.is_permanent());
            assert_eq!(error.encoded(), "backend.errors.imapDraftSyncUnsupported");
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn imap_draft_cleanup_failure_stops_later_saves_before_another_append() {
        let message_id = "<draft@example.test>";
        let raw = format!("Message-ID: {message_id}\r\n\r\nNew revision");
        for verdict in ["OK expunged", "NO expunge refused"] {
            let (mut session, server) = scripted_mailbox(vec![
                capabilities("IMAP4rev1 UIDPLUS"),
                draft_search(message_id, " 7"),
                (
                    format!("APPEND \"Drafts\" (\\Draft) {{{}}}", raw.len()),
                    raw.clone(),
                    "OK [APPENDUID 42 9] appended",
                ),
                mark_deleted("7", "OK marked"),
                ("UID EXPUNGE 7".into(), String::new(), verdict),
            ])
            .await;
            let result = ImapProvider::append_replacement_draft(
                &mut session,
                "Drafts",
                raw.as_bytes(),
                message_id,
                Some(message_id),
            )
            .await;
            if verdict.starts_with("OK") {
                let uploaded = result.unwrap();
                assert_eq!(uploaded.id, encode_imap_draft_ref("Drafts", message_id));
                assert_eq!(uploaded.version.as_deref(), Some("42:9"));
            } else {
                let error = result.unwrap_err();
                assert!(error.is_permanent());
                assert_eq!(error.encoded(), "backend.errors.imapDraftSyncNeedsReview");
            }
            drop(session);
            server.await.unwrap();
        }

        let (mut session, server) = scripted_mailbox(vec![
            capabilities("IMAP4rev1 UIDPLUS"),
            draft_search(message_id, " 7 9"),
        ])
        .await;
        let error = ImapProvider::append_replacement_draft(
            &mut session,
            "Drafts",
            raw.as_bytes(),
            message_id,
            Some(message_id),
        )
        .await
        .unwrap_err();
        assert_eq!(error.encoded(), "backend.errors.imapDraftSyncNeedsReview");
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_delete_messages_refuses_unsupported_and_rejected_scoped_deletion() {
        let reference = crate::providers::traits::MessageRef {
            remote_id: "7".into(),
            source_folder: Some("Trash".into()),
            source_uidvalidity: Some(42),
        };
        for (caps, writes, expected) in [
            ("IMAP4rev1", vec![], super::IMAP_UID_EXPUNGE_UNSUPPORTED),
            (
                "IMAP4rev1 UIDPLUS",
                vec![
                    (
                        "SELECT \"Trash\"".into(),
                        "* 2 EXISTS\r\n* OK [UIDVALIDITY 42] generation\r\n".into(),
                        "OK selected",
                    ),
                    mark_deleted("7", "OK marked"),
                    ("UID EXPUNGE 7".into(), String::new(), "BAD refused"),
                ],
                "backend.errors.imapDeleteRefused",
            ),
        ] {
            let (mut session, server) =
                scripted_mailbox(std::iter::once(capabilities(caps)).chain(writes).collect()).await;
            let grouped =
                ImapProvider::message_refs_by_folder(std::slice::from_ref(&reference)).unwrap();
            let error = ImapProvider::delete_messages_on_session(&mut session, grouped)
                .await
                .unwrap_err();
            assert!(error.is_permanent());
            assert_eq!(error.encoded(), expected);
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_draft_revision_is_removed_only_in_the_generation_that_names_it() {
        let selected = |validity: u32| {
            (
                "SELECT \"Drafts\"".to_string(),
                format!("* 2 EXISTS\r\n* OK [UIDVALIDITY {validity}] generation\r\n"),
                "OK selected",
            )
        };
        // Only the named UID goes; there is no search that could catch a
        // replacement carrying the same Message-ID.
        let (mut session, server) = scripted_mailbox(vec![
            selected(42),
            capabilities("IMAP4rev1 UIDPLUS"),
            mark_deleted("7", "OK marked"),
            ("UID EXPUNGE 7".into(), String::new(), "OK expunged"),
        ])
        .await;
        ImapProvider::delete_draft_revision(&mut session, "Drafts", 42, 7)
            .await
            .unwrap();
        drop(session);
        server.await.unwrap();

        // A new generation may have reused the UID.
        let (mut session, server) = scripted_mailbox(vec![selected(43)]).await;
        ImapProvider::delete_draft_revision(&mut session, "Drafts", 42, 7)
            .await
            .unwrap();
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_delete_draft_checks_support_before_store_and_requires_store_ack() {
        let message_id = "<draft@example.test>";
        for (caps, store, expected) in [
            ("IMAP4rev1", None, super::IMAP_UID_EXPUNGE_UNSUPPORTED),
            (
                "IMAP4rev1 UIDPLUS",
                Some(mark_deleted("7", "NO denied")),
                "backend.errors.imapDeleteRefused",
            ),
        ] {
            let (mut session, server) = scripted_mailbox(
                [draft_search(message_id, " 7"), capabilities(caps)]
                    .into_iter()
                    .chain(store)
                    .collect(),
            )
            .await;
            let error = ImapProvider::delete_selected_draft(&mut session, message_id)
                .await
                .unwrap_err();
            assert!(error.is_permanent());
            assert_eq!(error.encoded(), expected);
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn imap_copy_move_reuses_scoped_expunge_support_across_folders() {
        let mut script = vec![capabilities("iMaP4rEv2")];
        for uid in ["7", "8"] {
            script.extend([
                (
                    format!("UID COPY {uid} \"Target\""),
                    String::new(),
                    "OK copied",
                ),
                mark_deleted(uid, "OK marked"),
                (format!("UID EXPUNGE {uid}"), String::new(), "OK expunged"),
            ]);
        }
        let (mut session, server) = scripted_mailbox(script).await;
        let mut uid_expunge = None;
        for uid in [7, 8] {
            ImapProvider::copy_and_remove_source(
                &mut session,
                "INBOX",
                &[uid],
                "Target",
                &mut uid_expunge,
                &mut crate::providers::traits::MoveReceipt::default(),
            )
            .await
            .unwrap();
        }
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_move_refusal_without_uidplus_stops_before_copy_or_store() {
        let reference = crate::providers::traits::MessageRef {
            remote_id: "7".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: Some(42),
        };
        for verdict in ["OK capabilities", "NO incomplete"] {
            let response = if verdict.starts_with("OK") {
                "* CAPABILITY IMAP4rev1\r\n"
            } else {
                "* CAPABILITY IMAP4rev1 UIDPLUS\r\n"
            };
            let (mut session, server) = scripted_mailbox(vec![
                (
                    "SELECT \"INBOX\"".into(),
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 42] generation\r\n".into(),
                    "OK selected",
                ),
                ("UID MOVE 7 \"Target\"".into(), String::new(), "BAD no MOVE"),
                ("CAPABILITY".into(), response.into(), verdict),
            ])
            .await;
            let grouped =
                ImapProvider::message_refs_by_folder(std::slice::from_ref(&reference)).unwrap();
            let error = ImapProvider::move_messages_on_session(&mut session, grouped, "Target")
                .await
                .unwrap_err();
            if verdict.starts_with("OK") {
                assert!(error.is_permanent());
                assert_eq!(error.encoded(), super::IMAP_UID_EXPUNGE_UNSUPPORTED);
            } else {
                assert!(!error.is_permanent());
                assert!(error.to_string().contains("no response"));
            }
            drop(session);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn imap_copy_move_refusal_leaves_source_untouched() {
        let (mut session, server) = scripted_mailbox(vec![
            capabilities("IMAP4rev1 UIDPLUS"),
            ("UID COPY 7 \"Target\"".into(), String::new(), "NO denied"),
        ])
        .await;
        let error = ImapProvider::copy_and_remove_source(
            &mut session,
            "INBOX",
            &[7],
            "Target",
            &mut None,
            &mut crate::providers::traits::MoveReceipt::default(),
        )
        .await
        .unwrap_err();
        assert!(error.is_permanent());
        assert_eq!(error.encoded(), super::IMAP_MOVE_COPY_REFUSED);
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_copy_move_with_possible_destination_copies_requires_manual_review() {
        let (mut session, server) = scripted_mailbox(vec![
            capabilities("IMAP4rev1 uidplus"),
            ("UID COPY 7 \"Target\"".into(), String::new(), "OK copied"),
            mark_deleted("7", "NO source not writable"),
            ("UID COPY 8 \"Target\"".into(), String::new(), ""),
        ])
        .await;
        let mut uid_expunge = None;
        for uid in [7, 8] {
            let error = ImapProvider::copy_and_remove_source(
                &mut session,
                "INBOX",
                &[uid],
                "Target",
                &mut uid_expunge,
                &mut crate::providers::traits::MoveReceipt::default(),
            )
            .await
            .unwrap_err();
            assert!(error.is_permanent(), "{error}");
            assert_eq!(error.encoded(), super::IMAP_MOVE_COPY_NEEDS_REVIEW);
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_imap_rejected_chunk_cannot_advance_the_incremental_cursor() {
        let (mut session, server) = scripted_mailbox(vec![(
            format!("UID FETCH 1,2,3 {}", super::MESSAGE_FETCH_ITEMS),
            "* 1 FETCH (UID 1)\r\n".into(),
            "NO incomplete",
        )])
        .await;
        let messages = (1..=3).map(|uid| listed(uid, 10)).collect::<Vec<_>>();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        let error = super::fetch_planned_chunks(&mut session, &plan, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(error.contains("no response"));
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn imap_flag_writes_require_ack() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID STORE 7 +FLAGS.SILENT (\\Seen)".into(),
            String::new(),
            "NO read only",
        )])
        .await;
        let error =
            super::ImapProvider::apply_uid_store(&mut session, "7", "+FLAGS.SILENT (\\Seen)")
                .await
                .unwrap_err();
        // A read-only folder never accepts the write; retrying would hold the
        // account's queue behind this row for good.
        assert!(
            matches!(&error, crate::sync::errors::SyncError::Permanent(key)
                if key == "backend.errors.imapFlagStoreRefused"),
            "{error:?}"
        );
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_flag_store_refused_with_a_busy_code_stays_retryable() {
        let (mut session, server) = scripted_mailbox(vec![(
            "UID STORE 7 +FLAGS.SILENT (\\Seen)".into(),
            String::new(),
            "NO [UNAVAILABLE] try later",
        )])
        .await;
        let error =
            super::ImapProvider::apply_uid_store(&mut session, "7", "+FLAGS.SILENT (\\Seen)")
                .await
                .unwrap_err();
        assert!(!error.is_permanent(), "{error:?}");
        drop(session);
        server.await.unwrap();
    }

    #[test]
    fn mutation_uid_sets_use_ranges_and_stay_bounded() {
        use super::ImapProvider as P;
        assert_eq!(P::uid_ranges(&[1, 2, 3, 7, 9, 10]), "1:3,7,9:10");
        assert_eq!(
            P::uid_ranges(&[u32::MAX - 1, u32::MAX]),
            "4294967294:4294967295"
        );
        let chunks = P::uid_chunks(&[5, 3, 3, 4, 1]);
        assert_eq!(chunks, vec![vec![1, 3, 4, 5]]);

        // 15k sparse UIDs: every command stays far below Dovecot's 64 KB line.
        let uids = (1..=15_000u32).map(|n| n * 2).collect::<Vec<_>>();
        let chunks = P::uid_chunks(&uids);
        assert_eq!(chunks.len(), 15);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 15_000);
        for chunk in &chunks {
            assert!(P::uid_ranges(chunk).len() < 8 * 1024);
        }
        // One contiguous run compresses to a single range per command.
        let run = (1..=15_000u32).collect::<Vec<_>>();
        assert_eq!(P::uid_ranges(&P::uid_chunks(&run)[0]), "1:1000");
    }

    #[tokio::test]
    async fn an_unsolicited_fetch_without_a_uid_is_not_kept() {
        let (mut session, server) = scripted_mailbox(vec![(
            format!("UID FETCH 1 {}", super::MESSAGE_FETCH_ITEMS),
            "* 9 FETCH (FLAGS (\\Seen))\r\n* 1 FETCH (UID 1 FLAGS () BODY[HEADER] {2}\r\n\r\n BODY[TEXT] {1}\r\nx)\r\n"
                .into(),
            "OK done",
        )])
        .await;
        let plan = super::plan_fetch(&[listed(1, 10)], TEST_LIMITS);
        let fetched = super::fetch_planned_chunks(&mut session, &plan, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(
            fetched
                .entries
                .iter()
                .map(|entry| entry.uid)
                .collect::<Vec<_>>(),
            vec![Some(1)]
        );
        drop(session);
        server.await.unwrap();
    }

    /// A chunk that breaks off keeps the chunks before it: the next run starts
    /// at the broken one instead of downloading everything again.
    #[tokio::test]
    async fn a_broken_chunk_keeps_the_chunks_that_arrived() {
        let (address, server) = chunk_server(1).await;
        let mut session = chunk_session(address).await;
        let messages: Vec<_> = (1..=7).map(|uid| listed(uid, 10)).collect();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);

        let fetched = tokio::time::timeout(
            Duration::from_secs(5),
            super::fetch_planned_chunks(&mut session, &plan, Duration::from_millis(100)),
        )
        .await
        .expect("the chunk deadline applies")
        .expect("progress before the break is kept");
        server.abort();

        assert_eq!(fetched.completed, 1);
        assert!(fetched.interrupted.unwrap().contains("timed out"));
        let mut uids: Vec<_> = fetched.entries.iter().filter_map(|e| e.uid).collect();
        uids.sort_unstable();
        assert_eq!(uids, vec![1, 2, 3]);
        assert!(fetched
            .entries
            .iter()
            .all(|entry| entry.text().is_some_and(|text| text.starts_with(b"body "))));
        assert_eq!(
            super::advance_after_chunks(0, 0, &plan, fetched.completed),
            (3, 3, 4)
        );
    }

    #[tokio::test]
    async fn a_first_chunk_that_breaks_off_fails_the_fetch() {
        let (address, server) = chunk_server(0).await;
        let mut session = chunk_session(address).await;
        let plan = super::plan_fetch(&[listed(1, 10)], TEST_LIMITS);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            super::fetch_planned_chunks(&mut session, &plan, Duration::from_millis(100)),
        )
        .await
        .expect("the chunk deadline applies");
        server.abort();
        assert!(result.unwrap_err().contains("timed out"));
    }

    #[tokio::test]
    async fn every_chunk_is_one_uid_fetch_in_ascending_order() {
        let (address, server) = chunk_server(usize::MAX).await;
        let mut session = chunk_session(address).await;
        let messages: Vec<_> = (1..=5).map(|uid| listed(uid, 10)).collect();
        let plan = super::plan_fetch(&messages, TEST_LIMITS);
        let fetched = super::fetch_planned_chunks(&mut session, &plan, Duration::from_secs(5))
            .await
            .expect("all chunks arrive");
        assert_eq!(fetched.completed, 2);
        assert!(fetched.interrupted.is_none());
        assert_eq!(fetched.entries.len(), 5);
        let _ = session.logout().await;
        let commands = server.await.unwrap();
        assert!(commands[0].ends_with(&format!("UID FETCH 1,2,3 {}", super::MESSAGE_FETCH_ITEMS)));
        assert!(commands[1].contains("UID FETCH 4,5 "));
    }

    /// A scripted IMAP server for workflow keywords: SELECT reports the given
    /// PERMANENTFLAGS and UIDVALIDITY 7, `UID FETCH` the given flags on UID
    /// 41, `UID STORE` answers `store_reply`. Returns the commands it saw.
    async fn keyword_server(
        permanent_flags: &'static str,
        flags: &'static str,
        store_reply: &'static str,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<String>>) {
        keyword_server_with_select(
            permanent_flags,
            flags,
            store_reply,
            "OK [READ-WRITE] selected",
        )
        .await
    }

    async fn keyword_server_with_select(
        permanent_flags: &'static str,
        flags: &'static str,
        store_reply: &'static str,
        select_reply: &'static str,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK ready\r\n").await.unwrap();
            let mut commands = Vec::new();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let command = line.trim_end().to_string();
                let tag = command.split_whitespace().next().unwrap().to_string();
                let verb = command
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                let reply = match verb.as_str() {
                    "SELECT" => format!(
                        "* FLAGS (\\Seen \\Flagged)\r\n* OK [PERMANENTFLAGS ({permanent_flags})] ok\r\n* 1 EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n{tag} {select_reply}\r\n"
                    ),
                    "UID" if command.contains(" FETCH ") => format!(
                        "* 1 FETCH (UID 41 FLAGS ({flags}))\r\n{tag} OK fetched\r\n"
                    ),
                    "UID" if command.contains(" STORE ") => format!("{tag} {store_reply} store\r\n"),
                    "LOGOUT" => format!("* BYE\r\n{tag} OK bye\r\n"),
                    _ => format!("{tag} OK done\r\n"),
                };
                commands.push(command);
                writer.write_all(reply.as_bytes()).await.unwrap();
                if verb == "LOGOUT" {
                    break;
                }
            }
            commands
        });
        (address, server)
    }

    fn inbox_copy(
        uidvalidity: u32,
        expected: Option<crate::workflow::remote_marker::WorkflowMarker>,
    ) -> super::MarkerFolderWrite {
        super::MarkerFolderWrite {
            uidvalidity,
            copies: vec![super::MarkerCopyRef {
                target: 0,
                uid: 41,
                expected,
            }],
        }
    }

    fn stores(commands: &[String]) -> Vec<String> {
        commands
            .iter()
            .filter(|command| command.contains("STORE"))
            .map(|command| command.split_once(' ').unwrap().1.to_string())
            .collect()
    }

    async fn write_marker(
        permanent_flags: &'static str,
        flags: &'static str,
        store_reply: &'static str,
        group: super::MarkerFolderWrite,
        marker: crate::workflow::remote_marker::WorkflowMarker,
    ) -> (super::MarkerFolderOutcome, Vec<String>) {
        let (address, server) = keyword_server(permanent_flags, flags, store_reply).await;
        let mut session = chunk_session(address).await;
        let outcome = super::store_workflow_marker(
            &mut session,
            "INBOX",
            &group,
            &marker.imap_keywords(),
            Duration::from_secs(5),
        )
        .await
        .expect("a marker write never fails on a server answer");
        session.logout().await.unwrap();
        (outcome, server.await.unwrap())
    }

    fn snooze(
        generation: u8,
        wake: Option<chrono::DateTime<chrono::Utc>>,
    ) -> crate::workflow::remote_marker::WorkflowMarker {
        crate::workflow::remote_marker::WorkflowMarker::Snoozed(
            crate::workflow::remote_marker::Snooze { wake, generation },
        )
    }

    /// A refusal in a later chunk keeps what the earlier chunks already wrote.
    #[tokio::test]
    async fn a_refused_marker_chunk_keeps_the_chunks_before_it() {
        let (mut session, server) = scripted_mailbox(vec![
            (
                "SELECT \"INBOX\"".into(),
                "* FLAGS (\\Seen)\r\n* OK [PERMANENTFLAGS (\\* \\Seen)] ok\r\n* 1001 EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n".into(),
                "OK [READ-WRITE] selected",
            ),
            (
                "UID STORE 1:1000 -FLAGS.SILENT ($Satchel-Snoozed $Satchel-Snooze2)".into(),
                String::new(),
                "OK stored",
            ),
            (
                "UID STORE 1:1000 +FLAGS.SILENT ($Satchel-Done)".into(),
                String::new(),
                "OK stored",
            ),
            (
                "UID STORE 1001 -FLAGS.SILENT ($Satchel-Snoozed $Satchel-Snooze2)".into(),
                String::new(),
                "NO read only",
            ),
        ])
        .await;
        let group = super::MarkerFolderWrite {
            uidvalidity: 7,
            copies: (1..=1001u32)
                .map(|uid| super::MarkerCopyRef {
                    target: uid as usize - 1,
                    uid,
                    expected: None,
                })
                .collect(),
        };
        let marker = crate::workflow::remote_marker::WorkflowMarker::Done;
        let outcome = super::store_workflow_marker(
            &mut session,
            "INBOX",
            &group,
            &marker.imap_keywords(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            super::MarkerFolderOutcome::Interrupted {
                written: (0..1000).collect(),
                skipped: vec![],
                refused: true,
            }
        );
        // The accepted first chunk and the subsequent refusal both count.
        let mut refused = super::MarkerTally::new(1001, true);
        refused.add("INBOX", &group, outcome.clone());
        let refused = refused.report();
        assert!(refused.applied_in_inbox && refused.refused_in_inbox);
        assert_eq!(
            refused.targets[1000],
            crate::providers::traits::WorkflowMarkerWrite::Refused
        );
        let busy = match outcome.clone() {
            super::MarkerFolderOutcome::Interrupted {
                written, skipped, ..
            } => super::MarkerFolderOutcome::Interrupted {
                written,
                skipped,
                refused: false,
            },
            other => other,
        };
        let mut tally = super::MarkerTally::new(1001, true);
        tally.add("Archive", &group, busy);
        let report = tally.report();
        assert_eq!(
            report.targets[0],
            crate::providers::traits::WorkflowMarkerWrite::Applied
        );
        assert_eq!(
            report.targets[1000],
            crate::providers::traits::WorkflowMarkerWrite::Skipped
        );
        drop(session);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_snooze_writes_only_the_fixed_keywords_and_reads_nothing_first() {
        let (outcome, commands) = write_marker(
            "\\Seen \\Flagged \\*",
            "",
            "OK",
            inbox_copy(7, None),
            snooze(2, Some(chrono::Utc::now())),
        )
        .await;
        assert_eq!(
            outcome,
            super::MarkerFolderOutcome::Written { skipped: vec![] }
        );
        assert!(!commands.iter().any(|command| command.contains("FETCH")));
        assert_eq!(
            stores(&commands),
            vec![
                "UID STORE 41 -FLAGS.SILENT ($Satchel-Done)",
                "UID STORE 41 +FLAGS.SILENT ($Satchel-Snoozed $Satchel-Snooze2)",
            ]
        );
    }

    #[tokio::test]
    async fn a_server_without_custom_keywords_is_reported_not_written() {
        let (outcome, commands) = write_marker(
            "\\Seen \\Flagged \\Deleted",
            "",
            "OK",
            inbox_copy(7, None),
            crate::workflow::remote_marker::WorkflowMarker::Done,
        )
        .await;
        // Only the snapshot's PERMANENTFLAGS speak for the account; a push
        // just skips the folder.
        assert_eq!(outcome, super::MarkerFolderOutcome::Unavailable);
        assert!(stores(&commands).is_empty());
    }

    /// The blocker this guards: a `NO` on `UID STORE` (a full keyword table,
    /// a read-only folder) once became a transient error that retried forever
    /// at the head of the account's queue, holding every move behind it.
    #[tokio::test]
    async fn a_refused_store_is_an_outcome_not_an_error() {
        for reply in ["NO [LIMIT] too many user flags in mailbox", "BAD no"] {
            let (outcome, commands) = write_marker(
                "\\Seen \\*",
                "",
                reply,
                inbox_copy(7, None),
                crate::workflow::remote_marker::WorkflowMarker::Done,
            )
            .await;
            assert_eq!(outcome, super::MarkerFolderOutcome::Refused, "{reply}");
            assert_eq!(stores(&commands).len(), 1, "stops at the first refusal");
        }
    }

    /// RFC 5530 codes that say the refusal is temporary skip the folder and
    /// say nothing about keyword support; the account stays as it was.
    #[tokio::test]
    async fn a_busy_store_skips_the_folder_without_a_verdict() {
        for reply in [
            "NO [UNAVAILABLE] try again later",
            "NO [INUSE] mailbox in use",
            "NO [SERVERBUG] oops",
            "BAD [SERVERBUG] oops",
            "BAD [UNAVAILABLE] try again later",
        ] {
            let (outcome, _) = write_marker(
                "\\Seen \\*",
                "",
                reply,
                inbox_copy(7, None),
                crate::workflow::remote_marker::WorkflowMarker::Done,
            )
            .await;
            assert_eq!(outcome, super::MarkerFolderOutcome::Unavailable, "{reply}");
        }
        let mut tally = super::MarkerTally::new(1, true);
        tally.add(
            "INBOX",
            &inbox_copy(7, None),
            super::MarkerFolderOutcome::Unavailable,
        );
        let report = tally.report();
        assert!(!report.refused_in_inbox);
        assert_eq!(
            report.targets,
            vec![crate::providers::traits::WorkflowMarkerWrite::Skipped]
        );
    }

    #[test]
    fn only_a_leading_response_code_marks_a_refusal_as_temporary() {
        for code in [
            "UNAVAILABLE",
            "INUSE",
            "SERVERBUG",
            "EXPUNGEISSUED",
            "CORRUPTION",
        ] {
            let reason = format!("code: None, info: Some(\"[{code}] try later\")");
            assert!(super::refusal_is_temporary(&reason), "{code}");
            assert!(super::refusal_is_temporary(&format!(
                "[{}]",
                code.to_lowercase()
            )));
        }
        // The word elsewhere in the text, or another code, is a refusal.
        assert!(!super::refusal_is_temporary(
            "code: None, info: Some(\"keyword table full, not [INUSE]\")"
        ));
        assert!(!super::refusal_is_temporary(
            "code: None, info: Some(\"[LIMIT] too many user flags\")"
        ));
        assert!(!super::refusal_is_temporary("code: None, info: None"));
        assert!(!super::refusal_is_temporary(
            "code: None, info: Some(\"[INUSEFUL]\")"
        ));
    }

    #[tokio::test]
    async fn an_expunge_or_corruption_answer_skips_the_folder() {
        for reply in [
            "NO [EXPUNGEISSUED] some messages gone",
            "NO [CORRUPTION] index broken",
        ] {
            let (outcome, _) = write_marker(
                "\\Seen \\*",
                "",
                reply,
                inbox_copy(7, None),
                crate::workflow::remote_marker::WorkflowMarker::Done,
            )
            .await;
            assert_eq!(outcome, super::MarkerFolderOutcome::Unavailable, "{reply}");
        }
    }

    #[test]
    fn an_accepted_clear_does_not_vouch_for_keyword_support() {
        let mut clear = super::MarkerTally::new(1, false);
        clear.add(
            "INBOX",
            &inbox_copy(7, None),
            super::MarkerFolderOutcome::Written { skipped: vec![] },
        );
        let report = clear.report();
        assert!(!report.applied_in_inbox);
        assert_eq!(
            report.targets,
            vec![crate::providers::traits::WorkflowMarkerWrite::Applied]
        );
    }

    #[tokio::test]
    async fn a_refused_select_skips_the_folder() {
        let (address, server) =
            keyword_server_with_select("\\*", "", "OK", "NO [UNAVAILABLE] mailbox busy").await;
        let mut session = chunk_session(address).await;
        let outcome = super::store_workflow_marker(
            &mut session,
            "INBOX",
            &inbox_copy(7, None),
            &crate::workflow::remote_marker::WorkflowMarker::Done.imap_keywords(),
            Duration::from_secs(5),
        )
        .await
        .expect("not an error");
        session.logout().await.unwrap();
        assert_eq!(outcome, super::MarkerFolderOutcome::Unavailable);
        assert!(stores(&server.await.unwrap()).is_empty());
    }

    #[test]
    fn only_a_definite_inbox_refusal_and_an_inbox_store_reach_the_account() {
        let mut refused = super::MarkerTally::new(1, true);
        refused.add(
            "INBOX",
            &inbox_copy(7, None),
            super::MarkerFolderOutcome::Refused,
        );
        assert!(refused.report().refused_in_inbox);

        let mut elsewhere = super::MarkerTally::new(1, true);
        elsewhere.add(
            "Archive",
            &inbox_copy(7, None),
            super::MarkerFolderOutcome::Refused,
        );
        assert!(!elsewhere.report().refused_in_inbox);

        let mut written = super::MarkerTally::new(1, true);
        written.add(
            "INBOX",
            &inbox_copy(7, None),
            super::MarkerFolderOutcome::Written { skipped: vec![] },
        );
        assert!(written.report().applied_in_inbox);
    }

    #[tokio::test]
    async fn clearing_the_marker_needs_no_keyword_permission() {
        let (outcome, commands) = write_marker(
            "\\Seen",
            "",
            "OK",
            inbox_copy(7, None),
            crate::workflow::remote_marker::WorkflowMarker::None,
        )
        .await;
        assert_eq!(
            outcome,
            super::MarkerFolderOutcome::Written { skipped: vec![] }
        );
        assert_eq!(
            stores(&commands),
            vec!["UID STORE 41 -FLAGS.SILENT ($Satchel-Done $Satchel-Snoozed $Satchel-Snooze2)"]
        );
    }

    #[tokio::test]
    async fn a_changed_uidvalidity_skips_the_folder_instead_of_failing() {
        let (outcome, commands) = write_marker(
            "\\*",
            "",
            "OK",
            inbox_copy(8, None),
            crate::workflow::remote_marker::WorkflowMarker::Done,
        )
        .await;
        assert_eq!(outcome, super::MarkerFolderOutcome::Unavailable);
        assert!(stores(&commands).is_empty());
    }

    #[tokio::test]
    async fn a_wake_clears_its_own_snooze_but_not_a_newer_one() {
        let own = snooze(1, Some(chrono::Utc::now()));
        let (outcome, commands) = write_marker(
            "\\*",
            "\\Seen $Satchel-Snoozed",
            "OK",
            inbox_copy(7, Some(own)),
            crate::workflow::remote_marker::WorkflowMarker::None,
        )
        .await;
        assert_eq!(
            outcome,
            super::MarkerFolderOutcome::Written { skipped: vec![] }
        );
        assert_eq!(stores(&commands).len(), 1);

        // Another device snoozed again meanwhile: the second generation.
        let (outcome, commands) = write_marker(
            "\\*",
            "\\Seen $Satchel-Snoozed $Satchel-Snooze2",
            "OK",
            inbox_copy(7, Some(own)),
            crate::workflow::remote_marker::WorkflowMarker::None,
        )
        .await;
        assert_eq!(
            outcome,
            super::MarkerFolderOutcome::Written { skipped: vec![0] }
        );
        assert!(stores(&commands).is_empty());
    }

    #[test]
    fn copies_of_many_threads_are_planned_per_folder() {
        let reference = |uid: &str, folder: &str, generation: Option<u32>| {
            crate::providers::traits::MessageRef {
                remote_id: uid.into(),
                source_folder: Some(folder.into()),
                source_uidvalidity: generation,
            }
        };
        let targets = vec![
            crate::providers::traits::MarkerTarget {
                refs: vec![
                    reference("1", "INBOX", Some(7)),
                    reference("9", "Sent", Some(3)),
                ],
                expected: None,
            },
            crate::providers::traits::MarkerTarget {
                refs: vec![
                    reference("2", "INBOX", Some(7)),
                    reference("x", "INBOX", Some(7)),
                ],
                expected: None,
            },
            crate::providers::traits::MarkerTarget {
                refs: vec![reference("3", "INBOX", None)],
                expected: None,
            },
        ];
        let plan = super::plan_marker_writes(&targets);
        assert_eq!(plan.keys().collect::<Vec<_>>(), vec!["INBOX", "Sent"]);
        assert_eq!(
            plan["INBOX"]
                .copies
                .iter()
                .map(|c| (c.target, c.uid))
                .collect::<Vec<_>>(),
            vec![(0, 1), (1, 2)]
        );
        let mut tally = super::MarkerTally::new(3, true);
        tally.add(
            "INBOX",
            &plan["INBOX"],
            super::MarkerFolderOutcome::Written { skipped: vec![] },
        );
        tally.add("Sent", &plan["Sent"], super::MarkerFolderOutcome::Refused);
        let report = tally.report();
        use crate::providers::traits::WorkflowMarkerWrite::*;
        assert_eq!(report.targets, vec![Applied, Applied, Refused]);
        assert!(!report.refused_in_inbox);
    }

    struct FakeSentFolder {
        lookup: super::SentLookup,
        lookups: usize,
        appended: usize,
    }

    impl FakeSentFolder {
        fn new(lookup: super::SentLookup) -> Self {
            Self {
                lookup,
                lookups: 0,
                appended: 0,
            }
        }
    }

    #[async_trait::async_trait]
    impl super::SentFolderOps for FakeSentFolder {
        async fn lookup(&mut self, _folder: &str, _raw: &[u8], _id: &str) -> super::SentLookup {
            self.lookups += 1;
            self.lookup.clone()
        }
        async fn append(&mut self, _folder: &str, _raw: &[u8]) -> Result<(), String> {
            self.appended += 1;
            Ok(())
        }
    }

    /// A server that answers SEARCH with UID 5 and the given FETCH reply,
    /// and records every command it saw.
    async fn sent_folder_server(
        fetch_reply: &'static str,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut reader = tokio::io::BufReader::new(reader);
            writer.write_all(b"* OK ready\r\n").await.unwrap();
            let mut commands = Vec::new();
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    break;
                }
                let command = line.trim_end().to_string();
                let tag = command.split_whitespace().next().unwrap().to_string();
                let verb = command
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                let reply = match verb.as_str() {
                    "SELECT" => format!("* 1 EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n{tag} OK [READ-WRITE] selected\r\n"),
                    "UID" if command.contains(" SEARCH ") => format!("* SEARCH 5\r\n{tag} OK done\r\n"),
                    "UID" if command.contains(" FETCH ") => fetch_reply.replace("{tag}", &tag),
                    "APPEND" => format!("{tag} NO no appends in this test\r\n"),
                    "LOGOUT" => format!("* BYE\r\n{tag} OK bye\r\n"),
                    _ => format!("{tag} OK done\r\n"),
                };
                commands.push(command);
                writer.write_all(reply.as_bytes()).await.unwrap();
                if verb == "LOGOUT" {
                    break;
                }
            }
            commands
        });
        (address, server)
    }

    async fn file_against(
        fetch_reply: &'static str,
        retry: bool,
    ) -> (crate::sync::errors::SyncResult<()>, Vec<String>) {
        let (address, server) = sent_folder_server(fetch_reply).await;
        let mut session = chunk_session(address).await;
        let result = {
            let mut ops = super::ImapSentOps {
                session: &mut session,
                append_timeout: Duration::from_secs(5),
            };
            super::file_sent_copy(&mut ops, "Sent", RAW_WITH_DATE, retry).await
        };
        session.logout().await.unwrap();
        (result, server.await.unwrap())
    }

    const RAW_WITH_DATE: &[u8] = b"Message-ID: <a@example.test>\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\nbody";

    fn appends(commands: &[String]) -> usize {
        commands.iter().filter(|c| c.contains(" APPEND ")).count()
    }

    #[tokio::test]
    async fn a_refused_header_fetch_never_authorises_another_append() {
        let (result, commands) = file_against("{tag} NO refused\r\n", true).await;
        result.expect_err("the lookup could not settle");
        assert_eq!(appends(&commands), 0);
    }

    #[tokio::test]
    async fn a_hit_without_a_usable_header_keeps_the_job() {
        let (result, commands) = file_against("{tag} OK done\r\n", true).await;
        result.expect_err("no header came back");
        assert_eq!(appends(&commands), 0);
    }

    #[tokio::test]
    async fn the_stored_copy_found_by_its_header_is_not_appended_again() {
        let (result, commands) = file_against(
            "* 1 FETCH (UID 5 BODY[HEADER] {93}\r\nMessage-ID: <a@example.test>\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\n)\r\n{tag} OK done\r\n",
            true,
        )
        .await;
        result.expect("already filed");
        assert_eq!(appends(&commands), 0);
    }

    const RAW: &[u8] = b"Message-ID: <a@example.test>\r\nSubject: x\r\n\r\nbody";

    #[tokio::test]
    async fn a_sent_copy_the_server_already_stored_is_not_appended_again() {
        use super::SentLookup::*;
        // The first attempt reached the server but its answer was lost.
        let mut stored = FakeSentFolder::new(Present);
        super::file_sent_copy(&mut stored, "Sent", RAW, true)
            .await
            .unwrap();
        assert_eq!(stored.appended, 0);
        let mut missing = FakeSentFolder::new(Absent);
        super::file_sent_copy(&mut missing, "Sent", RAW, true)
            .await
            .unwrap();
        assert_eq!(missing.appended, 1);
    }

    #[tokio::test]
    async fn a_first_attempt_appends_without_searching() {
        // A hit on a first attempt would be someone else's message.
        let mut folder = FakeSentFolder::new(super::SentLookup::Present);
        super::file_sent_copy(&mut folder, "Sent", RAW, false)
            .await
            .unwrap();
        assert_eq!((folder.lookups, folder.appended), (0, 1));
    }

    #[tokio::test]
    async fn an_inconclusive_lookup_keeps_the_job_instead_of_guessing() {
        let mut folder = FakeSentFolder::new(super::SentLookup::Unknown("SELECT refused".into()));
        super::file_sent_copy(&mut folder, "Sent", RAW, true)
            .await
            .expect_err("neither append nor drop the copy");
        assert_eq!(folder.appended, 0);
        // A copy without a Message-ID cannot be told apart from another one.
        let mut anonymous = FakeSentFolder::new(super::SentLookup::Absent);
        super::file_sent_copy(&mut anonymous, "Sent", b"Subject: x\r\n\r\nbody", true)
            .await
            .expect_err("unverifiable");
        assert_eq!(anonymous.appended, 0);
    }

    #[test]
    fn a_stored_message_must_match_the_copy_beyond_its_message_id() {
        use super::Evidence::*;
        let ours = b"Message-ID: <a@example.test>\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\nbody";
        assert_eq!(
            super::sent_evidence(
                ours,
                "Message-ID: <a@example.test>\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\nX-Other: 1\r\n\r\n"
            ),
            Match
        );
        assert_eq!(
            super::sent_evidence(
                ours,
                "Message-ID: <a@example.test>\r\nDate: Tue, 2 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\n"
            ),
            Mismatch
        );
        // Missing headers prove nothing, unless another one disagrees.
        assert_eq!(
            super::sent_evidence(ours, "Message-ID: <a@example.test>\r\n\r\n"),
            Insufficient
        );
        assert_eq!(
            super::sent_evidence(
                ours,
                "Message-ID: <a@example.test>\r\nDate: Tue, 2 Jan 2026 10:00:00 +0000\r\n\r\n"
            ),
            Mismatch
        );
        // Present but blank is no evidence either way.
        assert_eq!(
            super::sent_evidence(
                ours,
                "Message-ID: <a@example.test>\r\nDate:\r\nFrom: \r\n\r\n"
            ),
            Insufficient
        );
    }

    fn fetched(uid: u32, header: &str) -> super::SyncFetch {
        super::SyncFetch {
            uid: Some(uid),
            header: Some(header.as_bytes().to_vec()),
            ..Default::default()
        }
    }

    #[test]
    fn a_confirmed_match_wins_over_an_incomplete_candidate_and_any_doubt_means_unknown() {
        use super::SentLookup::*;
        let ours = RAW_WITH_DATE;
        let partial = fetched(4, "Message-ID: <a@example.test>\r\n\r\n");
        let other = fetched(
            6,
            "Message-ID: <a@example.test>\r\nDate: Tue, 2 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\n",
        );
        let ours_stored = fetched(
            5,
            "Message-ID: <a@example.test>\r\nDate: Mon, 1 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\n",
        );
        assert!(matches!(
            super::judge_sent_candidates(ours, &[4, 5], &[partial, ours_stored]),
            Present
        ));
        let partial = fetched(4, "Message-ID: <a@example.test>\r\n\r\n");
        assert!(matches!(
            super::judge_sent_candidates(ours, &[6, 4], &[other, partial]),
            Unknown(_)
        ));
        let other = fetched(
            6,
            "Message-ID: <a@example.test>\r\nDate: Tue, 2 Jan 2026 10:00:00 +0000\r\nFrom: me@example.test\r\n\r\n",
        );
        assert!(matches!(
            super::judge_sent_candidates(ours, &[6], &[other]),
            Absent
        ));
    }

    #[tokio::test]
    async fn a_hit_with_only_a_message_id_never_authorises_another_append() {
        let (result, commands) = file_against(
            "* 1 FETCH (UID 5 BODY[HEADER] {32}\r\nMessage-ID: <a@example.test>\r\n\r\n)\r\n{tag} OK done\r\n",
            true,
        )
        .await;
        result.expect_err("the header cannot confirm the copy");
        assert_eq!(appends(&commands), 0);
    }

    #[test]
    fn the_message_id_is_read_from_the_header_block_only() {
        assert_eq!(
            super::raw_message_id(
                b"Subject: x\r\nmessage-id:\r\n <folded@example.test>\r\n\r\nbody"
            ),
            Some("<folded@example.test>".to_string())
        );
        assert_eq!(
            super::raw_message_id(b"Subject: x\r\n\r\nMessage-ID: <body@example.test>"),
            None
        );
    }

    #[test]
    fn self_filing_smtp_hosts_are_recognised() {
        assert!(super::smtp_host_files_sent_copy("smtp.gmail.com"));
        assert!(super::smtp_host_files_sent_copy("SMTP.Office365.com."));
        assert!(super::smtp_host_files_sent_copy("smtp-mail.outlook.com"));
        assert!(!super::smtp_host_files_sent_copy("smtp.fastmail.com"));
        assert!(!super::smtp_host_files_sent_copy(
            "smtp.gmail.com.example.net"
        ));
    }

    #[test]
    fn the_submission_host_and_login_decide_whether_the_server_files_the_copy() {
        use super::{submission_files_sent_copy as files, SentCopyMode::*};
        let me = "me@example.test";
        assert!(files(Auto, "smtp.gmail.com", me, "imap.gmail.com", me));
        assert!(files(
            Auto,
            "smtp.office365.com",
            "ME@example.test",
            "outlook.office365.com",
            me
        ));
        // Reading from Gmail but submitting through another relay: no copy
        // would exist without ours.
        assert!(!files(Auto, "smtp.relay.example", me, "imap.gmail.com", me));
        // Submitting through Gmail for a mailbox somewhere else.
        assert!(!files(Auto, "smtp.gmail.com", me, "imap.example.test", me));
        assert!(!files(
            Auto,
            "smtp.gmail.com",
            me,
            "outlook.office365.com",
            me
        ));
        // A different login can file into a different mailbox.
        assert!(!files(
            Auto,
            "smtp.office365.com",
            "shared@example.test",
            "outlook.office365.com",
            me
        ));
        assert!(files(
            Skip,
            "smtp.relay.example",
            me,
            "imap.example.test",
            me
        ));
        assert!(!files(Append, "smtp.gmail.com", me, "imap.gmail.com", me));
    }

    #[test]
    fn sent_copy_mode_is_read_from_the_smtp_section() {
        let provider = |smtp: &str| {
            let config = format!(
                r#"{{"imap":{{"host":"imap.example.test","username":"me@example.test","password":"x","smtp":{smtp}}}}}"#
            );
            let provider = super::ImapProvider::from_account_config(&config, "me@example.test")
                .expect("config");
            provider.config.expect("runtime config").sent_copy
        };
        assert_eq!(
            provider(r#"{"host":"smtp.example.test"}"#),
            super::SentCopyMode::Auto
        );
        assert_eq!(
            provider(r#"{"host":"smtp.example.test","sent_copy":"skip"}"#),
            super::SentCopyMode::Skip
        );
    }

    #[test]
    fn gmail_imap_hosts_are_recognised() {
        assert!(super::is_gmail_imap_host("imap.gmail.com"));
        assert!(super::is_gmail_imap_host("IMAP.GoogleMail.com."));
        assert!(!super::is_gmail_imap_host("imap.fastmail.com"));
        assert!(!super::is_gmail_imap_host("gmail.com.example.net"));
    }

    #[test]
    fn keywords_on_a_fetched_copy_become_its_marker() {
        use async_imap::types::Flag;
        let flags = vec![
            Flag::Seen,
            Flag::Custom("$Satchel-Done".into()),
            Flag::Custom("$Forwarded".into()),
        ];
        assert_eq!(
            super::workflow_marker_from_flags(flags.into_iter()),
            crate::workflow::remote_marker::WorkflowMarker::Done
        );
        assert!(super::allows_custom_keywords(&[
            Flag::Seen,
            Flag::MayCreate
        ]));
        assert!(!super::allows_custom_keywords(&[Flag::Seen, Flag::Flagged]));
        assert!(!super::allows_custom_keywords(&[]));
    }
}
