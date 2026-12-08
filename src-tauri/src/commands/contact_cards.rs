//! Address-book cards: editing with provider write-back, vCard and CSV.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use satchel_core::contact_cards::vcard::{parse_vcards, write_csv, write_vcard, VcardVersion};
use satchel_core::contact_cards::writeback::{self, SaveCard};
use satchel_core::contact_cards::CardFields;
use satchel_core::db::contact_cards::{self as store, CardError, ContactCard};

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
    /// local | synced | pending | conflict | failed
    pub sync_state: String,
    pub sync_error: Option<String>,
    /// The server's version while `sync_state` is `conflict`.
    pub conflict: Option<CardFields>,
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
            sync_state: card.sync_state,
            sync_error: card.sync_error,
            conflict: card.conflict,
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
pub async fn list_contact_destinations(
    pool: tauri::State<'_, SqlitePool>,
) -> CommandResult<Vec<ContactDestinationDto>> {
    Ok(writeback::contact_destinations(pool.inner())
        .await?
        .into_iter()
        .map(|destination| ContactDestinationDto {
            account_id: destination.account_id,
            email: destination.email,
            provider: destination.provider.as_str().to_owned(),
            can_write: destination.can_write,
        })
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
) -> CommandResult<ContactCardDto> {
    Ok(
        writeback::resolve_conflict(pool.inner(), &state.queue, &id, keep_local)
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
    let (file, _access) = state.read_grants.open_file(&app, &path).await?;
    super::file_limits::guard_import_size(std::path::Path::new(&path)).await?;
    let raw = super::file_limits::read_bounded(file).await?;
    let text = String::from_utf8_lossy(&raw);
    let mut result = ContactImportResult {
        imported: 0,
        skipped: 0,
        failed: 0,
    };
    for card in parse_vcards(&text) {
        let outcome = writeback::save_card(
            pool.inner(),
            &state.queue,
            SaveCard {
                id: None,
                account_id: account_id.clone(),
                fields: card.fields,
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

/// Write the address book to a file the user chose: vCard 3.0 or 4.0, or CSV.
#[tauri::command]
pub async fn export_contacts(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    pool: tauri::State<'_, SqlitePool>,
    path: String,
    format: String,
) -> CommandResult<ContactExportResult> {
    let destination = state.write_grants.take_export(&app, &path)?;
    let cards = store::list(pool.inner()).await?;
    let body = match format.as_str() {
        "csv" => write_csv(cards.iter().map(|card| &card.fields)),
        "vcard4" | "vcard3" => {
            let version = VcardVersion::parse((format == "vcard4").then_some("4.0"));
            cards
                .iter()
                .map(|card| write_vcard(&card.fields, &card.id, &[], version))
                .collect::<String>()
        }
        _ => {
            return Err(CommandError::new(
                "backend.errors.contactExportFormatInvalid",
            ))
        }
    };
    tokio::fs::write(destination.path(), body)
        .await
        .map_err(|error| CommandError::unexpected(format!("write {path}: {error}")))?;
    destination.publish(&app).await?;
    Ok(ContactExportResult {
        count: cards.len() as i64,
    })
}
