//! Persisted send snapshots used by draft restoration and the app outbox.
use super::outgoing::OutgoingMessageInput;
use crate::sync::queue::{QueuedAction, ACTION_SEND_MESSAGE};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendActionPayload {
    pub account_id: String,
    /// Identity saved with the queued snapshot, before a reset can replace its row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_reference: Option<crate::db::remote_content::ContentReference>,
    /// The draft's local revision this send owns; edits after it are not sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_revision: Option<i64>,
    pub input: OutgoingMessageInput,
    /// RFC3339 timestamp at which to actually send. None means "immediately".
    #[serde(default)]
    pub scheduled_for: Option<String>,
    /// Stable Message-ID header — same value used as `messages.message_id_header`
    /// after persist. Generated once at action build time so retries reuse it.
    #[serde(default)]
    pub message_id_header: Option<String>,
}

pub fn build_send_action(
    account_id: String,
    input: OutgoingMessageInput,
    scheduled_for: Option<DateTime<Utc>>,
) -> Result<QueuedAction, String> {
    // A Delta Chat group finds its messages by Message-ID too ("Outgoing
    // groups messages": `Gr.<group-id>.<unique data>`).
    let group_id = input
        .chat
        .as_ref()
        .and_then(|chat| chat.group_id.as_deref())
        .filter(|id| crate::chat::is_valid_group_id(id));
    let message_id_header = match group_id {
        Some(group_id) => crate::chat::group_message_id(group_id, "satchel.local"),
        None => format!("<{}@satchel.local>", uuid::Uuid::new_v4()),
    };
    let payload = SendActionPayload {
        account_id: account_id.clone(),
        draft_reference: None,
        draft_revision: None,
        input,
        scheduled_for: scheduled_for.map(|t| t.to_rfc3339()),
        message_id_header: Some(message_id_header),
    };
    let payload_value =
        serde_json::to_value(&payload).map_err(|err| format!("encode send payload: {err}"))?;

    let mut action = QueuedAction::new(account_id, ACTION_SEND_MESSAGE, payload_value);
    if let Some(when) = scheduled_for {
        action = action.scheduled(when);
    } else {
        action.status = "sending".into();
    }
    Ok(action)
}
