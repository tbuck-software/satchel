//! Address-book cards: editing with provider write-back, vCard and CSV.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use satchel_core::contact_cards::groups;
use satchel_core::contact_cards::vcard::{
    csv_header, csv_rows, parse_vcards_bytes, without_uid, write_vcard, VcardVersion,
};
use satchel_core::contact_cards::writeback::{self, SaveBase, SaveCard};
use satchel_core::contact_cards::{CardEmail, CardFields};
use satchel_core::db::contact_cards::{self as store, CardError, ContactCard};
use satchel_core::db::contact_groups::{self as group_store, ContactGroup};

use super::error::{CommandError, CommandResult};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/", optional_fields = nullable)
)]
pub struct ContactCardDto {
    pub id: String,
    pub account_id: Option<String>,
    pub provider: String,
    pub fields: CardFields,
    /// What an edit opened on: sent back with the save so a card that moved on
    /// meanwhile becomes a conflict instead of being overwritten.
    pub revision: i64,
    /// The server's version of the card; sent back with the save like `revision`.
    pub etag: Option<String>,
    /// local | synced | pending | conflict | failed
    pub sync_state: String,
    pub sync_error: Option<String>,
    /// The server's version while `sync_state` is `conflict`.
    pub conflict: Option<CardFields>,
    /// changed | deleted while `sync_state` is `conflict`.
    pub conflict_kind: Option<String>,
    /// A delete is waiting for, or contested by, the server.
    pub deleting: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ContactCard> for ContactCardDto {
    fn from(card: ContactCard) -> Self {
        Self {
            id: card.id,
            account_id: card.account_id,
            provider: card.provider,
            fields: card.fields,
            revision: card.revision,
            etag: card.etag,
            sync_state: card.sync_state,
            sync_error: card.sync_error,
            conflict: card.conflict,
            conflict_kind: card.conflict_kind,
            deleting: card.pending_op == "delete",
            created_at: card.created_at,
            updated_at: card.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/", optional_fields = nullable)
)]
pub struct SaveContactCardInput {
    #[serde(default)]
    pub id: Option<String>,
    /// The account to create the card in; none keeps it on this device.
    #[serde(default)]
    pub account_id: Option<String>,
    pub fields: CardFields,
    /// An edit: the groups of `fields` the user changed (`emails`, `notes`, ...).
    /// The rest keep what the card holds now.
    #[serde(default)]
    pub changed: Option<Vec<String>>,
    /// An edit: the revision the editor opened on.
    #[serde(default)]
    pub base_revision: Option<i64>,
    /// An edit: the etag the editor opened on.
    #[serde(default)]
    pub base_etag: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/")
)]
pub struct ContactCardDetailDto {
    pub card: ContactCardDto,
    /// The account behind the card and whether this device may write it, so a
    /// profile opened cold can offer the consent action.
    pub destination: Option<ContactDestinationDto>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/")
)]
pub struct ContactDestinationDto {
    pub account_id: String,
    pub email: String,
    pub provider: String,
    /// Whether the stored sign-in may write contacts; false asks for consent.
    pub can_write: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/")
)]
pub struct ContactImportResult {
    pub imported: i64,
    /// Cards whose address already belongs to a contact, or that were empty.
    pub skipped: i64,
    pub failed: i64,
    /// Cards left out for being over a size or property bound.
    pub oversized: i64,
    /// The file held more cards than one import takes.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/")
)]
pub struct ContactExportResult {
    pub count: i64,
}

impl From<writeback::ContactDestination> for ContactDestinationDto {
    fn from(destination: writeback::ContactDestination) -> Self {
        Self {
            account_id: destination.account_id,
            email: destination.email,
            provider: destination.provider.as_str().to_owned(),
            can_write: destination.can_write,
        }
    }
}

impl From<CardError> for CommandError {
    fn from(error: CardError) -> Self {
        match error {
            CardError::NotFound => Self::new("backend.errors.contactNotFound"),
            CardError::EmailInUse(email) => {
                Self::new("backend.errors.contactEmailInUse").with_param("email", email)
            }
            CardError::Empty => Self::new("backend.errors.contactEmpty"),
            CardError::AccountUnsupported => Self::new("backend.errors.contactAccountUnsupported"),
            CardError::WritePermissionRequired => Self::new(writeback::WRITE_PERMISSION_KEY),
            CardError::ConflictUnresolved => Self::new("backend.errors.contactConflictUnresolved"),
            CardError::Stale => Self::new("backend.errors.contactChangedMeanwhile"),
            CardError::ProviderLimit(key) => Self::new(&key),
            CardError::Group(key) => Self::new(key),
            CardError::Queue(error) => {
                tracing::error!(%error, "contact write could not be queued");
                Self::new("backend.errors.contactPersistenceFailed")
            }
            CardError::Persistence(error) => {
                tracing::error!(error = ?error, "contact card persistence failed");
                Self::new("backend.errors.contactPersistenceFailed")
            }
        }
    }
}

#[tauri::command]
pub async fn list_contact_cards(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<ContactCardDto>> {
    Ok(store::list(pool.inner().as_ref())
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

#[tauri::command]
pub async fn get_contact_card(
    pool: tauri::State<'_, crate::db::ReadPool>,
    id: String,
) -> CommandResult<ContactCardDetailDto> {
    let card = {
        let mut conn = pool
            .inner()
            .as_ref()
            .acquire()
            .await
            .map_err(CardError::from)?;
        store::get(&mut conn, &id)
            .await?
            .ok_or(CardError::NotFound)?
    };
    let destination = match &card.account_id {
        Some(account) => writeback::contact_destination(pool.inner().as_ref(), account)
            .await?
            .map(Into::into),
        None => None,
    };
    Ok(ContactCardDetailDto {
        card: card.into(),
        destination,
    })
}

#[tauri::command]
pub async fn list_contact_destinations(
    pool: tauri::State<'_, SqlitePool>,
) -> CommandResult<Vec<ContactDestinationDto>> {
    Ok(writeback::contact_destinations(pool.inner())
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

#[tauri::command]
pub async fn save_contact_card(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    input: SaveContactCardInput,
) -> CommandResult<ContactCardDto> {
    Ok(writeback::save_card(
        pool.inner(),
        &state.queue,
        SaveCard {
            id: input.id,
            account_id: input.account_id,
            fields: input.fields,
            changed: input.changed,
            base: input.base_revision.map(|revision| SaveBase {
                revision,
                etag: input.base_etag,
            }),
            ..Default::default()
        },
    )
    .await?
    .into())
}

#[tauri::command]
pub async fn delete_contact_card(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    id: String,
) -> CommandResult<()> {
    Ok(writeback::delete_card(pool.inner(), &state.queue, &id).await?)
}

#[tauri::command]
pub async fn resolve_contact_card_conflict(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    id: String,
    keep_local: bool,
    revision: Option<i64>,
) -> CommandResult<ContactCardDto> {
    Ok(
        writeback::resolve_conflict(pool.inner(), &state.queue, &id, keep_local, revision)
            .await?
            .into(),
    )
}

#[tauri::command]
pub async fn retry_contact_card(
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    id: String,
) -> CommandResult<ContactCardDto> {
    Ok(writeback::retry_card(pool.inner(), &state.queue, &id)
        .await?
        .into())
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/contact_cards/")
)]
pub struct ContactGroupDto {
    pub account_id: String,
    pub resource_name: String,
    pub name: String,
    /// Google's own group: shown, never changed.
    pub system: bool,
    /// The version shown, which a rename names.
    pub etag: Option<String>,
}

impl From<ContactGroup> for ContactGroupDto {
    fn from(group: ContactGroup) -> Self {
        Self {
            account_id: group.account_id,
            resource_name: group.resource_name,
            name: group.name,
            system: group.system,
            etag: group.etag,
        }
    }
}

#[tauri::command]
pub async fn list_contact_groups(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<ContactGroupDto>> {
    Ok(group_store::list(pool.inner().as_ref())
        .await
        .map_err(CardError::from)?
        .into_iter()
        .map(Into::into)
        .collect())
}

/// The signed-in route for a group change, after the write grant is confirmed.
async fn group_session(pool: &SqlitePool, account_id: &str) -> CommandResult<writeback::Session> {
    writeback::require_write(pool, account_id).await?;
    writeback::Session::open(pool, account_id, &writeback::Endpoints::default())
        .await
        .map_err(|error| {
            tracing::warn!(error = %error.encoded(), "contact group sign-in failed");
            CommandError::new("backend.errors.contactGroupFailed")
        })
}

#[tauri::command]
pub async fn create_contact_group(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    name: String,
) -> CommandResult<ContactGroupDto> {
    let session = group_session(pool.inner(), &account_id).await?;
    let client = satchel_core::utils::http::client();
    Ok(
        groups::create_group(pool.inner(), &session, &client, &account_id, &name)
            .await?
            .into(),
    )
}

#[tauri::command]
pub async fn rename_contact_group(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    resource_name: String,
    name: String,
    base_etag: Option<String>,
) -> CommandResult<ContactGroupDto> {
    let session = group_session(pool.inner(), &account_id).await?;
    let client = satchel_core::utils::http::client();
    Ok(groups::rename_group(
        pool.inner(),
        &session,
        &client,
        &account_id,
        &resource_name,
        &name,
        base_etag.as_deref(),
    )
    .await?
    .into())
}

#[tauri::command]
pub async fn delete_contact_group(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    resource_name: String,
) -> CommandResult<()> {
    let session = group_session(pool.inner(), &account_id).await?;
    let client = satchel_core::utils::http::client();
    Ok(groups::delete_group(pool.inner(), &session, &client, &account_id, &resource_name).await?)
}

/// Import every card of a `.vcf` file the user picked. Cards whose address is
/// already taken by another contact are skipped, not merged.
#[tauri::command]
pub async fn import_contacts_vcard(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    path: String,
    account_id: Option<String>,
) -> CommandResult<ContactImportResult> {
    if let Some(account) = &account_id {
        writeback::require_write(pool.inner(), account).await?;
    }
    let (file, _access) = state.read_grants.open_file(&app, &path).await?;
    super::file_limits::guard_import_size(std::path::Path::new(&path)).await?;
    let raw = super::file_limits::read_bounded(file).await?;
    let parsed = parse_vcards_bytes(&raw);
    let mut result = ContactImportResult {
        imported: 0,
        skipped: 0,
        failed: 0,
        oversized: parsed.oversized as i64,
        truncated: parsed.truncated,
    };
    for card in parsed.cards {
        let outcome = writeback::save_card(
            pool.inner(),
            &state.queue,
            SaveCard {
                id: None,
                account_id: account_id.clone(),
                fields: card.fields,
                uid: card.uid,
                extra: card.extra,
                ..Default::default()
            },
        )
        .await;
        match outcome {
            Ok(_) => result.imported += 1,
            Err(CardError::EmailInUse(_) | CardError::Empty) => result.skipped += 1,
            // The whole import would fail the same way for each card.
            Err(error @ (CardError::WritePermissionRequired | CardError::AccountUnsupported)) => {
                return Err(error.into());
            }
            Err(error) => {
                tracing::warn!(error = ?error, "contact import skipped a card");
                result.failed += 1;
            }
        }
    }
    Ok(result)
}

/// The UID a card goes out with: the one it came in with, else its own id.
fn export_uid(card: &ContactCard) -> String {
    let from_server = card
        .remote_raw
        .as_deref()
        .and_then(|raw| parse_vcards_bytes(raw.as_bytes()).cards.into_iter().next())
        .and_then(|parsed| parsed.uid);
    from_server
        .or_else(|| card.create_key.clone())
        .unwrap_or_else(|| card.id.clone())
}

/// Write the address book to a file the user chose: vCard 3.0 or 4.0, or CSV.
#[tauri::command]
pub async fn export_contacts(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    path: String,
    format: String,
    include_correspondents: Option<bool>,
) -> CommandResult<ContactExportResult> {
    use tokio::io::AsyncWriteExt;
    let version = match format.as_str() {
        "csv" => None,
        "vcard4" | "vcard3" => Some(VcardVersion::parse((format == "vcard4").then_some("4.0"))),
        _ => {
            return Err(CommandError::new(
                "backend.errors.contactExportFormatInvalid",
            ))
        }
    };
    let destination = state.write_grants.take_export(&app, &path)?;
    let io = |error: std::io::Error| CommandError::unexpected(format!("write {path}: {error}"));
    let file = tokio::fs::File::create(destination.path())
        .await
        .map_err(io)?;
    let mut out = tokio::io::BufWriter::new(file);
    let count = write_export(
        pool.inner(),
        &mut out,
        version,
        include_correspondents.unwrap_or(false),
    )
    .await?;
    out.flush().await.map_err(io)?;
    drop(out);
    destination.publish(&app).await?;
    Ok(ContactExportResult { count })
}

/// The saved cards and, on request, a minimal one for every correspondent
/// without a card. Both are read a page at a time. Returns how many went out.
async fn write_export<W: tokio::io::AsyncWrite + Unpin>(
    pool: &SqlitePool,
    out: &mut W,
    version: Option<VcardVersion>,
    include_correspondents: bool,
) -> CommandResult<i64> {
    use tokio::io::AsyncWriteExt;
    let io = |error: std::io::Error| CommandError::unexpected(format!("write export: {error}"));
    if version.is_none() {
        out.write_all(csv_header().as_bytes()).await.map_err(io)?;
    }
    let mut count = 0i64;
    let mut after: Option<String> = None;
    loop {
        let cards = store::page(pool, after.as_deref(), store::CARD_PAGE).await?;
        let Some(last) = cards.last() else { break };
        after = Some(last.id.clone());
        let chunk = match version {
            None => csv_rows(cards.iter().map(|card| &card.fields)),
            Some(version) => cards
                .iter()
                .map(|card| {
                    // The UID goes out once, as the card's own, not again from the extras.
                    let extra = without_uid(&card.vcard_extra);
                    write_vcard(&card.fields, &export_uid(card), &extra, version)
                })
                .collect(),
        };
        count += cards.len() as i64;
        out.write_all(chunk.as_bytes()).await.map_err(io)?;
    }
    if !include_correspondents {
        return Ok(count);
    }
    let mut after: Option<String> = None;
    loop {
        let rows = store::plain_contacts_page(pool, after.as_deref(), store::CARD_PAGE).await?;
        let Some((last, _)) = rows.last() else { break };
        after = Some(last.clone());
        let fields: Vec<CardFields> = rows
            .into_iter()
            .map(|(email, name)| CardFields {
                display_name: name,
                emails: vec![CardEmail {
                    value: email,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect();
        let chunk = match version {
            None => csv_rows(&fields),
            Some(version) => fields
                .iter()
                .map(|f| {
                    let uid = f
                        .emails
                        .first()
                        .map(|e| e.value.clone())
                        .unwrap_or_default();
                    write_vcard(f, &uid, &[], version)
                })
                .collect(),
        };
        count += fields.len() as i64;
        out.write_all(chunk.as_bytes()).await.map_err(io)?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_export_holds_saved_contacts_and_correspondents_only_on_request() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        writeback::save_card(
            &pool,
            &satchel_core::sync::queue::SyncQueue::new(),
            SaveCard {
                fields: CardFields {
                    display_name: Some("Saved Person".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
        satchel_core::db::contacts::ContactRepository::new(&pool)
            .touch("wrote@example.test", Some("Only Wrote"))
            .await
            .unwrap();
        for (include, expected) in [(false, 1), (true, 2)] {
            let mut out = Vec::new();
            let count = write_export(&pool, &mut out, Some(VcardVersion::V3), include)
                .await
                .unwrap();
            let text = String::from_utf8(out).unwrap();
            assert_eq!(count, expected);
            assert!(text.contains("Saved Person"));
            assert_eq!(text.contains("wrote@example.test"), include);
        }
    }
}
