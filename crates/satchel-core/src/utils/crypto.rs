use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::TryRng as _;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub use super::keychain_gate::{
    is_keychain_access_error, KEYCHAIN_ACCESS_DENIED, KEYCHAIN_PROMPT_PENDING,
};
#[cfg(desktop)]
use super::keychain_gate::{Access, KeychainFailure, GATE};
use super::master_key_guard;
pub use super::master_key_guard::KeyCheck;

/// No associated data: a blob decrypts wherever it is pasted. Read, never written.
const LEGACY_PREFIX: &str = "enc:v1:";
/// Bound to its column and row through AES-GCM associated data.
const ENCRYPTED_PREFIX: &str = "enc:v2:";

/// Where a secret is stored. A ciphertext only decrypts at the place it was
/// written for, so a row copied onto another account's row is refused rather
/// than handed to that account's provider.
#[derive(Debug, Clone, Copy)]
pub struct SecretContext<'a> {
    column: &'static str,
    row: &'a str,
}

impl<'a> SecretContext<'a> {
    pub fn account_config(account_id: &'a str) -> Self {
        Self {
            column: "accounts.config",
            row: account_id,
        }
    }
    pub fn push_link(id: &'a str) -> Self {
        Self {
            column: "desktop_push_links.credential",
            row: id,
        }
    }

    // Key material is bound to its column only: re-import replaces key rows
    // under new ids, and S/MIME rows get theirs inside the repository.
    pub fn pgp_armored_key() -> Self {
        Self {
            column: "pgp_keys.armored_key",
            row: "",
        }
    }
    pub fn pgp_passphrase() -> Self {
        Self {
            column: "pgp_keys.passphrase",
            row: "",
        }
    }
    pub fn smime_private_key() -> Self {
        Self {
            column: "smime_certificates.pem_private_key_encrypted",
            row: "",
        }
    }
    pub fn oauth_code_verifier(state: &'a str) -> Self {
        Self {
            column: "oauth_flow_sessions.encrypted_code_verifier",
            row: state,
        }
    }
    /// A translation engine's API key, bound to the engine it was saved for.
    /// Translation is gone (ADR 0024); backups of older profiles still re-wrap it.
    pub fn translation_api_key(engine: &'a str) -> Self {
        Self {
            column: "translation_engine_keys.encrypted_api_key",
            row: engine,
        }
    }
    /// A master key wrapped for a backup; one per file, so no row.
    pub fn wrapped_master_key() -> Self {
        Self {
            column: "backup.master_key",
            row: "",
        }
    }

    fn associated_data(&self) -> Vec<u8> {
        format!("{}|{}", self.column, self.row).into_bytes()
    }
}

/// Cached master key.
///
/// Populated once during startup (which knows the profile directory for the
/// file fallback) so background workers — the IDLE supervisor, the outbox, the
/// RSS poller — can decrypt account credentials without threading a path
/// through every call site.
static MASTER_KEY: super::master_key_cache::MasterKeyCache =
    super::master_key_cache::MasterKeyCache::new();

/// The profile the key belongs to, so a retry after a failed startup load asks
/// the same keychain account instead of a shared one.
static PROFILE_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

fn remember_profile_dir(profile_dir: &Path) {
    *PROFILE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(profile_dir.to_path_buf());
}

/// The profile directory the key loader was last pointed at.
pub fn remembered_profile_dir() -> Option<std::path::PathBuf> {
    PROFILE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Start the shared load off the UI thread before registering credential users.
pub fn start_master_key_load(profile_dir: std::path::PathBuf) {
    remember_profile_dir(&profile_dir);
    MASTER_KEY.start(move || load_master_key_uncached(&profile_dir));
}

pub fn init_master_key(profile_dir: &Path) -> Result<(), String> {
    load_or_create_master_key(profile_dir).map(|_| ())
}

fn cached_master_key() -> Result<[u8; 32], String> {
    #[cfg(test)]
    if let Some(error) = key_failure::injected() {
        return Err(error);
    }
    // A waiter on the startup load gets that load's unlabelled error.
    MASTER_KEY
        .load(load_key_without_profile)
        .map_err(key_load_failure)
}

/// Stands in for a locked keychain on the calling thread; tests have a fixed key.
#[cfg(test)]
pub(crate) mod key_failure {
    thread_local! {
        static FAILURE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) fn inject(error: Option<&str>) {
        FAILURE.with(|failure| *failure.borrow_mut() = error.map(str::to_string));
    }

    pub(super) fn injected() -> Option<String> {
        FAILURE.with(|failure| failure.borrow().clone())
    }
}

/// Labels a load failure so callers can tell an unreadable key from bad data.
fn key_load_failure(error: String) -> String {
    if error == master_key_guard::CREDENTIAL_KEY_MISSING
        || super::keychain_gate::is_key_unavailable(&error)
    {
        error
    } else {
        format!("{}: {error}", super::keychain_gate::KEY_UNAVAILABLE_PREFIX)
    }
}

/// The profile's key, loaded off the async executor. Loading can wait for the
/// profile key lock, so ask before taking SQLite's write lock.
pub async fn master_key() -> Result<[u8; 32], String> {
    MASTER_KEY.load_async(load_key_without_profile).await
}

/// Await startup without holding an async executor thread during keychain prompts.
pub async fn wait_for_master_key() -> Result<(), String> {
    master_key().await.map(|_| ())
}

fn load_key_without_profile() -> Result<[u8; 32], String> {
    if cfg!(any(test, feature = "test-support")) {
        return Ok([7; 32]);
    }
    key_for_remembered_profile(
        remembered_profile_dir().as_deref(),
        load_master_key_uncached,
    )
}

/// Never a different account than startup used: without a profile, fail closed.
fn key_for_remembered_profile(
    profile_dir: Option<&Path>,
    load: impl FnOnce(&Path) -> Result<[u8; 32], String>,
) -> Result<[u8; 32], String> {
    let Some(profile_dir) = profile_dir else {
        return Err("credential key unavailable: profile directory unknown".to_string());
    };
    load(profile_dir).map_err(key_load_failure)
}

/// Lets the keychain request that last asked, or was refused, ask once. Call
/// only after the app has said why the system will ask.
pub fn consent_to_keychain_prompts() {
    #[cfg(desktop)]
    GATE.consent();
}

/// Loads the key now that the user has agreed to the system's question.
pub fn unlock_master_key(profile_dir: &Path) -> Result<(), String> {
    consent_to_keychain_prompts();
    match load_or_create_master_key(profile_dir) {
        // Joined a silent read that was already under way: read again.
        Err(error) if error == KEYCHAIN_PROMPT_PENDING => load_or_create_master_key(profile_dir),
        result => result,
    }
    .map(drop)
}

/// Records the loaded key's check value in the database, or compares against it.
/// A mismatch means the key in use is not the one that sealed the stored secrets:
/// the cached key is dropped, so every later use authenticates again and the
/// profile reads as locked until the right key is back or a reset replaces it.
pub async fn verify_master_key_against(
    pool: &sqlx::SqlitePool,
) -> Result<master_key_guard::KeyCheck, String> {
    let key = MASTER_KEY.load_async(load_key_without_profile).await?;
    let check = master_key_guard::verify_or_record(pool, &key)
        .await
        .map_err(|err| err.to_string())?;
    if check == master_key_guard::KeyCheck::Mismatch {
        MASTER_KEY.forget();
        #[cfg(desktop)]
        GATE.forget_keys();
    }
    Ok(check)
}

/// Encrypt a secret without the profile directory after startup initialization.
pub fn encrypt_secret(value: &str, context: SecretContext<'_>) -> Result<String, String> {
    encrypt_aead_with_key(value, &cached_master_key()?, context)
}

/// Counterpart to `encrypt_secret`. A value without Satchel's ciphertext
/// marker is an error, not a plaintext to pass through.
pub fn decrypt_secret(value: &str, context: SecretContext<'_>) -> Result<String, String> {
    if !is_encrypted(value) {
        return Err("protected secret is not encrypted".to_string());
    }
    decrypt_with_key(value, &cached_master_key()?, context)
}

pub fn is_encrypted(value: &str) -> bool {
    value.starts_with(ENCRYPTED_PREFIX) || value.starts_with(LEGACY_PREFIX)
}

/// Written before secrets were bound to their row; rewritten on the next write.
pub fn is_legacy_encrypted(value: &str) -> bool {
    value.starts_with(LEGACY_PREFIX)
}

/// Inject a deterministic master key so tests exercise the real encrypt and
/// decrypt paths without depending on a reachable system keychain.
#[cfg(any(test, feature = "test-support"))]
pub fn seed_master_key_for_tests() {
    let _ = MASTER_KEY.load(|| Ok([7_u8; 32]));
}
#[cfg(not(any(test, feature = "test-support")))]
const KEYRING_SERVICE: &str = "satchel";
#[cfg(any(test, feature = "test-support"))]
const KEYRING_SERVICE: &str = "satchel-test-credentials";
const KEYRING_ACCOUNT: &str = "pgp-master-key-v1";

/// Marks an exported master key that is wrapped under a user passphrase.
/// Format: `wrapped:v1:<m_cost>:<t_cost>:<p_cost>:<salt_b64>:<enc:v2:…>`.
/// Costs and salt travel with the file so raising them later stays readable.
const WRAPPED_KEY_PREFIX: &str = "wrapped:v1:";

/// Message key for a wrapped export handed no passphrase.
pub const BACKUP_PASSPHRASE_REQUIRED: &str = "backend.errors.backupPassphraseRequired";
/// Message key for a wrapped export the passphrase does not open.
pub const BACKUP_PASSPHRASE_REJECTED: &str = "backend.errors.backupPassphraseRejected";

/// New backups use 64 MiB and three passes; older cost profiles remain readable.
const WRAP_M_COST: u32 = 64 * 1024;
const WRAP_T_COST: u32 = 3;
const WRAP_P_COST: u32 = 1;
pub const BACKUP_PASSPHRASE_TOO_SHORT: &str = "backend.errors.backupPassphraseTooShort";
pub const BACKUP_PASSPHRASE_MIN_CHARS: usize = 12;

pub fn validate_backup_passphrase(passphrase: &str) -> Result<(), String> {
    if passphrase.chars().count() < BACKUP_PASSPHRASE_MIN_CHARS {
        return Err(BACKUP_PASSPHRASE_TOO_SHORT.to_string());
    }
    Ok(())
}

fn derive_wrapping_key(
    passphrase: &str,
    salt: &[u8],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<[u8; 32], String> {
    // Reject untrusted costs before Argon2 allocates or starts work.
    if !(8..=128 * 1024).contains(&m_cost)
        || !(1..=6).contains(&t_cost)
        || !(1..=4).contains(&p_cost)
        || !(8..=64).contains(&salt.len())
    {
        return Err("invalid key derivation parameters".to_string());
    }
    let params = argon2::Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|err| format!("invalid key derivation parameters: {err}"))?;
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut derived = [0_u8; 32];
    argon
        .hash_password_into(passphrase.as_bytes(), salt, &mut derived)
        .map_err(|err| format!("key derivation failed: {err}"))?;
    Ok(derived)
}

fn wrap_master_key(key: &[u8; 32], passphrase: &str) -> Result<String, String> {
    validate_backup_passphrase(passphrase)?;
    let salt = random_bytes::<16>()?;
    let wrapping = derive_wrapping_key(passphrase, &salt, WRAP_M_COST, WRAP_T_COST, WRAP_P_COST)?;
    let sealed = encrypt_aead_with_key(
        &STANDARD.encode(key),
        &wrapping,
        SecretContext::wrapped_master_key(),
    )?;
    Ok(format!(
        "{WRAPPED_KEY_PREFIX}{WRAP_M_COST}:{WRAP_T_COST}:{WRAP_P_COST}:{}:{sealed}",
        STANDARD.encode(salt)
    ))
}

fn unwrap_master_key(value: &str, passphrase: Option<&str>) -> Result<[u8; 32], String> {
    let Some(passphrase) = passphrase.filter(|value| !value.is_empty()) else {
        return Err(BACKUP_PASSPHRASE_REQUIRED.to_string());
    };
    let payload = value
        .strip_prefix(WRAPPED_KEY_PREFIX)
        .ok_or_else(|| "not a wrapped master key".to_string())?;
    let parts: Vec<&str> = payload.splitn(5, ':').collect();
    let [m_cost, t_cost, p_cost, salt, sealed] = parts[..] else {
        return Err("malformed wrapped master key".to_string());
    };
    let parse = |value: &str| {
        value
            .parse::<u32>()
            .map_err(|_| "malformed wrapped master key".to_string())
    };
    let salt = STANDARD
        .decode(salt)
        .map_err(|_| "malformed wrapped master key".to_string())?;
    let wrapping = derive_wrapping_key(
        passphrase,
        &salt,
        parse(m_cost)?,
        parse(t_cost)?,
        parse(p_cost)?,
    )?;
    // AES-GCM rejects a wrong key at the tag, so this is the passphrase check.
    let decoded = decrypt_with_key(sealed, &wrapping, SecretContext::wrapped_master_key())
        .map_err(|_| BACKUP_PASSPHRASE_REJECTED.to_string())?;
    decode_key_material(decoded.trim())
}

/// Whether a backup directory holds a master key anyone can read.
pub fn backup_master_key_is_plaintext(directory: &Path) -> bool {
    crate::db::MASTER_KEY_FILES.iter().any(|name| {
        std::fs::read_to_string(directory.join(name))
            .is_ok_and(|value| !value.trim_start().starts_with(WRAPPED_KEY_PREFIX))
    })
}

/// Whether a backup directory carries a passphrase-wrapped master key.
pub fn backup_master_key_is_wrapped(directory: &Path) -> bool {
    crate::db::MASTER_KEY_FILES.iter().any(|name| {
        std::fs::read_to_string(directory.join(name))
            .is_ok_and(|value| value.trim_start().starts_with(WRAPPED_KEY_PREFIX))
    })
}

/// Automatic macOS backups reference a separate keychain item instead of exporting plaintext.
pub const LOCAL_BACKUP_KEY_MARKER: &str = "master-key.keychain";

pub fn backup_master_key_count(directory: &Path) -> usize {
    crate::db::MASTER_KEY_FILES
        .iter()
        .filter(|name| directory.join(name).is_file())
        .count()
        + usize::from(directory.join(LOCAL_BACKUP_KEY_MARKER).is_file())
}

#[cfg(desktop)]
fn local_backup_key_account(directory: &Path) -> Result<Option<String>, String> {
    let marker = directory.join(LOCAL_BACKUP_KEY_MARKER);
    if !marker.is_file() {
        return Ok(None);
    }
    let account = std::fs::read_to_string(marker)
        .map_err(|_| "backend.errors.restoreStagingChanged".to_string())?;
    let account = account.trim();
    let suffix = account.strip_prefix("pgp-master-key-v1:").unwrap_or("");
    if suffix.len() != 64
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("backend.errors.restoreStagingChanged".to_string());
    }
    Ok(Some(account.to_string()))
}

#[cfg(desktop)]
fn local_backup_master_key(
    directory: &Path,
    load: impl FnOnce(&str) -> Result<Option<[u8; 32]>, String>,
) -> Result<Option<[u8; 32]>, String> {
    let Some(account) = local_backup_key_account(directory)? else {
        return Ok(None);
    };
    load(&account)
        .map_err(|error| {
            if is_keychain_access_error(&error) {
                error
            } else {
                "backend.errors.restoreKeyUnavailable".to_string()
            }
        })?
        .map(Some)
        .ok_or_else(|| "backend.errors.restoreKeyUnavailable".to_string())
}

/// Remove the snapshot only when the marker belongs to this backup directory.
pub fn remove_local_backup_master_key(directory: &Path) -> Result<(), String> {
    #[cfg(desktop)]
    remove_local_backup_master_key_with(directory, |account| {
        delete_keychain_account(account).map_err(|error| {
            if is_keychain_access_error(&error) {
                error
            } else {
                "backend.errors.restoreKeyUnavailable".to_string()
            }
        })
    })?;
    #[cfg(mobile)]
    let _ = directory;
    Ok(())
}

#[cfg(desktop)]
fn remove_local_backup_master_key_with(
    directory: &Path,
    remove: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let Some(account) = local_backup_key_account(directory)? else {
        return Ok(());
    };
    if account != profile_keyring_account(directory) {
        return Err("backend.errors.restoreStagingChanged".to_string());
    }
    remove(&account)
}

/// Read exported keys or an automatic backup's local keychain snapshot. This never changes
/// the active OS key or the process-wide key cache.
///
/// Both shapes are accepted: the wrapped form written since SEC-08 and the
/// bare base64 an older Satchel wrote, so an existing backup still restores.
pub fn backup_master_keys(
    directory: &Path,
    passphrase: Option<&str>,
) -> Result<Vec<[u8; 32]>, String> {
    let mut keys = Vec::new();
    for name in crate::db::MASTER_KEY_FILES {
        let path = directory.join(name);
        if path.is_file() {
            let value = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
            keys.push(parse_backup_key(&value, passphrase)?);
        }
    }
    #[cfg(desktop)]
    if let Some(key) = local_backup_master_key(directory, load_keychain_account)? {
        keys.push(key);
    }
    #[cfg(mobile)]
    if directory.join(LOCAL_BACKUP_KEY_MARKER).is_file() {
        return Err("backend.errors.restoreKeyUnavailable".to_string());
    }
    Ok(keys)
}

/// The key in the contents of a backup's key file, wrapped or bare.
pub fn parse_backup_key(contents: &str, passphrase: Option<&str>) -> Result<[u8; 32], String> {
    let value = contents.trim();
    if value.starts_with(WRAPPED_KEY_PREFIX) {
        unwrap_master_key(value, passphrase)
    } else {
        decode_key_material(value)
    }
}

pub fn backup_key_is_wrapped(contents: &str) -> bool {
    contents.trim_start().starts_with(WRAPPED_KEY_PREFIX)
}

/// Export the key actually used by this profile, including keychain-only
/// installations. The caller owns the user-selected backup directory.
///
/// With a passphrase the file holds no key bytes at all. Without one it holds
/// the bare key, which is why the caller has to have taken an explicit opt-out
/// from the user first.
pub fn export_master_key(
    profile: &Path,
    destination: &Path,
    passphrase: Option<&str>,
) -> Result<usize, String> {
    let key = load_or_create_master_key(profile)?;
    let contents = match passphrase.filter(|value| !value.is_empty()) {
        Some(passphrase) => wrap_master_key(&key, passphrase)?,
        None => STANDARD.encode(key),
    };
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new_in(destination).map_err(|e| e.to_string())?;
    file.write_all(contents.as_bytes())
        .and_then(|_| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    file.persist(destination.join(crate::db::MASTER_KEY_FILES[0]))
        .map_err(|e| e.to_string())?;
    Ok(1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialRef {
    pub account_id: String,
    pub key: String,
}

/// Key material, salts and nonces come straight from the OS CSPRNG.
fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut out = [0_u8; N];
    rand::rngs::SysRng
        .try_fill_bytes(&mut out)
        .map_err(|err| format!("system random source unavailable: {err}"))?;
    Ok(out)
}

pub fn encrypt_aead(
    value: &str,
    profile_dir: &Path,
    context: SecretContext<'_>,
) -> Result<String, String> {
    let key = load_or_create_master_key(profile_dir)?;
    encrypt_aead_with_key(value, &key, context)
}

/// Values without a ciphertext marker are returned unchanged; PGP rows from
/// before encryption existed still rely on that.
pub fn decrypt_aead(
    value: &str,
    profile_dir: &Path,
    context: SecretContext<'_>,
) -> Result<String, String> {
    if !is_encrypted(value) {
        return Ok(value.to_string());
    }
    let key = load_or_create_master_key(profile_dir)?;
    decrypt_with_key(value, &key, context)
}

pub fn decrypt_with_key(
    value: &str,
    key: &[u8; 32],
    context: SecretContext<'_>,
) -> Result<String, String> {
    let (payload, associated_data) = if let Some(payload) = value.strip_prefix(ENCRYPTED_PREFIX) {
        (payload, context.associated_data())
    } else if let Some(payload) = value.strip_prefix(LEGACY_PREFIX) {
        (payload, Vec::new())
    } else {
        return Err("invalid encrypted secret format".to_string());
    };
    let (nonce_encoded, ciphertext_encoded) = payload
        .split_once(':')
        .ok_or_else(|| "invalid encrypted secret format".to_string())?;
    let nonce_bytes = STANDARD
        .decode(nonce_encoded)
        .map_err(|err| err.to_string())?;
    let ciphertext = STANDARD
        .decode(ciphertext_encoded)
        .map_err(|err| err.to_string())?;
    if nonce_bytes.len() != 12 {
        return Err("invalid encrypted secret nonce".to_string());
    }

    let cipher = Aes256Gcm::new_from_slice(key).map_err(|err| err.to_string())?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|_| "invalid encrypted secret nonce".to_string())?;
    let plain = cipher
        .decrypt(
            &nonce,
            aes_gcm::aead::Payload {
                msg: &ciphertext,
                aad: &associated_data,
            },
        )
        .map_err(|_| "failed to decrypt protected secret".to_string())?;
    String::from_utf8(plain).map_err(|err| err.to_string())
}

pub fn encrypt_aead_with_key(
    value: &str,
    key: &[u8; 32],
    context: SecretContext<'_>,
) -> Result<String, String> {
    seal_v2(value, key, context, random_bytes::<12>()?)
}

/// The one `enc:v2` encoder; the nonce is a parameter so tests can pin it.
fn seal_v2(
    value: &str,
    key: &[u8; 32],
    context: SecretContext<'_>,
    nonce_bytes: [u8; 12],
) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|err| err.to_string())?;
    let nonce = Nonce::from(nonce_bytes);
    let associated_data = context.associated_data();
    let ciphertext = cipher
        .encrypt(
            &nonce,
            aes_gcm::aead::Payload {
                msg: value.as_bytes(),
                aad: &associated_data,
            },
        )
        .map_err(|err| err.to_string())?;

    let encoded_nonce = STANDARD.encode(nonce_bytes);
    let encoded_ciphertext = STANDARD.encode(ciphertext);
    Ok(format!(
        "{ENCRYPTED_PREFIX}{encoded_nonce}:{encoded_ciphertext}"
    ))
}

/// `profile_dir` is `<AppData>/satchel`: the desktop file fallback lives there
/// beside the database. Mobile never touches it.
pub fn load_or_create_master_key(profile_dir: &Path) -> Result<[u8; 32], String> {
    remember_profile_dir(profile_dir);
    MASTER_KEY.load(|| load_master_key_uncached(profile_dir))
}

fn load_master_key_uncached(profile_dir: &Path) -> Result<[u8; 32], String> {
    if cfg!(any(test, feature = "test-support")) {
        return Ok([7; 32]);
    }
    let _lock = lock_profile_keys(profile_dir)?;
    load_master_key_locked(profile_dir)
}

/// The cached key, if one is loaded in this process.
pub fn peek_master_key() -> Option<[u8; 32]> {
    MASTER_KEY.peek()
}

/// Every key stored for this profile (fallback file, keychain entry, other path
/// spelling, shared legacy entry) and the first read error, for a decision that
/// must not rest on one candidate. Reads the shared entry, so only call it for a
/// profile whose key the loader has already found lost.
pub fn stored_candidate_keys(profile_dir: &Path) -> (Vec<[u8; 32]>, Option<String>) {
    if cfg!(any(test, feature = "test-support")) {
        let _ = profile_dir;
        return (Vec::new(), None);
    }
    #[cfg(mobile)]
    {
        initialize_mobile_keyring().map_or_else(
            |err| (Vec::new(), Some(err)),
            |()| match keyring_core::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
                .and_then(|entry| entry.get_secret())
            {
                Ok(bytes) => decode_raw_key_material(&bytes)
                    .map_or_else(|err| (Vec::new(), Some(err)), |key| (vec![key], None)),
                Err(keyring_core::Error::NoEntry) => (Vec::new(), None),
                Err(err) => (Vec::new(), Some(err.to_string())),
            },
        )
    }
    #[cfg(desktop)]
    {
        let account = profile_keyring_account(profile_dir);
        let accounts = std::iter::once(account.clone())
            .chain(canonical_keyring_account(profile_dir).filter(|alias| *alias != account))
            .chain(crate::backup::pending_recovery_accounts(profile_dir));
        let mut results = profile_key_files(profile_dir);
        results.extend(accounts.map(|account| load_keychain_account(&account)));
        results.push(shared_if_sealed(profile_dir, load_master_key_from_keychain));
        let mut keys = Vec::new();
        let mut error = None;
        for result in results {
            match result {
                Ok(found) => keys.extend(found),
                Err(err) => error = error.or(Some(err)),
            }
        }
        (keys, error)
    }
}

/// Selection, creation and reset of the key take turns across processes. Not
/// reentrant: a second handle in the same process waits for the first.
pub fn lock_profile_keys(profile_dir: &Path) -> Result<std::fs::File, String> {
    crate::db::profile_lock::lock_keys(profile_dir)
}

/// The loader proper. The caller holds [`lock_profile_keys`], so a key another
/// process just created is found here rather than replaced.
pub fn load_master_key_locked(profile_dir: &Path) -> Result<[u8; 32], String> {
    if cfg!(any(test, feature = "test-support")) {
        return Ok([7; 32]);
    }
    #[cfg(mobile)]
    {
        load_or_create_mobile_master_key(profile_dir)
    }
    #[cfg(desktop)]
    {
        let account = profile_keyring_account(profile_dir);
        let alias = canonical_keyring_account(profile_dir).filter(|alias| *alias != account);
        let staged = crate::backup::pending_recovery_accounts(profile_dir);
        let guard = |candidate: Option<&[u8; 32]>| master_key_guard::admit(profile_dir, candidate);
        let key = load_desktop_master_key(
            profile_dir,
            || load_keychain_account(&account),
            |key| {
                store_keychain_account(&account, key)?;
                if let Some(alias) = &alias {
                    store_alias_if_free(alias, key);
                }
                Ok(())
            },
            // Another spelling of this profile's own path.
            || alias.as_deref().map_or(Ok(None), load_keychain_account),
            || {
                staged_or_shared(&staged, load_keychain_account, &guard, || {
                    shared_if_sealed(profile_dir, load_master_key_from_keychain)
                })
            },
            plaintext_fallback_allowed(),
            guard,
        )?;
        // Only an authenticated key reaches this point; best effort for a
        // changed path spelling.
        if let Some(alias) = &alias {
            if matches!(load_keychain_account(&account), Ok(Some(stored)) if stored == key) {
                store_alias_if_free(alias, &key);
            }
        }
        Ok(key)
    }
}

/// Creates a replacement master key and stores it as the profile's key. Only
/// for an authorised reset, with [`lock_profile_keys`] held: the old key is
/// gone and its secrets with it.
pub fn mint_replacement_master_key(profile_dir: &Path) -> Result<[u8; 32], String> {
    let key = random_bytes::<32>()?;
    store_profile_key(profile_dir, &key)?;
    Ok(key)
}

fn store_profile_key(profile_dir: &Path, key: &[u8; 32]) -> Result<(), String> {
    if cfg!(any(test, feature = "test-support")) {
        return Ok(());
    }
    replace_profile_key(&OsKeyEntries, profile_dir, key)?;
    #[cfg(desktop)]
    {
        // A fallback file would win over the keychain on the next start.
        let stale = master_key_file_path(profile_dir);
        if stale.exists() {
            let aside =
                stale.with_extension(format!("replaced-{}", chrono::Utc::now().timestamp()));
            std::fs::rename(&stale, &aside).map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

/// What the profile's own key looks like to the loader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveKey {
    Available([u8; 32]),
    /// Locked or unreachable; the stored key may well still be there.
    Unavailable,
    /// Gone: only a backup's own key can keep its secrets readable.
    Missing,
}

impl LiveKey {
    pub fn from_load(result: Result<[u8; 32], String>) -> Self {
        match result {
            Ok(key) => Self::Available(key),
            Err(error) if error == master_key_guard::CREDENTIAL_KEY_MISSING => Self::Missing,
            Err(_) => Self::Unavailable,
        }
    }
}

/// Keychain entries by account name, injectable so tests never touch the OS store.
pub trait KeyEntries: Send + Sync {
    fn read(&self, account: &str) -> Result<Option<[u8; 32]>, String>;
    fn write(&self, account: &str, key: &[u8; 32]) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
    /// The key the loader would use now. Call with [`lock_profile_keys`] held.
    fn live_key(&self, profile_dir: &Path) -> LiveKey;
    /// Names the process: its reads can show writes that never reached disk.
    fn session(&self) -> String {
        static SESSION: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| uuid::Uuid::new_v4().to_string());
        SESSION.clone()
    }
}

/// The operating system's credential store.
pub struct OsKeyEntries;

#[cfg(desktop)]
impl KeyEntries for OsKeyEntries {
    fn live_key(&self, profile_dir: &Path) -> LiveKey {
        LiveKey::from_load(load_master_key_locked(profile_dir))
    }

    fn read(&self, account: &str) -> Result<Option<[u8; 32]>, String> {
        load_keychain_account(account)
    }

    fn write(&self, account: &str, key: &[u8; 32]) -> Result<(), String> {
        store_keychain_account(account, key)
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        delete_keychain_account(account)
    }
}

#[cfg(mobile)]
impl KeyEntries for OsKeyEntries {
    fn live_key(&self, profile_dir: &Path) -> LiveKey {
        LiveKey::from_load(load_master_key_locked(profile_dir))
    }

    fn read(&self, account: &str) -> Result<Option<[u8; 32]>, String> {
        initialize_mobile_keyring()?;
        match keyring_core::Entry::new(KEYRING_SERVICE, account)
            .and_then(|entry| entry.get_secret())
        {
            Ok(bytes) => decode_raw_key_material(&bytes).map(Some),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.to_string()),
        }
    }

    fn write(&self, account: &str, key: &[u8; 32]) -> Result<(), String> {
        initialize_mobile_keyring()?;
        keyring_core::Entry::new(KEYRING_SERVICE, account)
            .and_then(|entry| entry.set_secret(key))
            .map_err(|err| err.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        initialize_mobile_keyring()?;
        match keyring_core::Entry::new(KEYRING_SERVICE, account)
            .and_then(|entry| entry.delete_credential())
        {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }
}

/// The account holding this profile's master key.
pub(crate) fn profile_account(profile_dir: &Path) -> String {
    #[cfg(desktop)]
    {
        profile_keyring_account(profile_dir)
    }
    #[cfg(mobile)]
    {
        let _ = profile_dir;
        KEYRING_ACCOUNT.to_string()
    }
}

fn write_verified(entries: &dyn KeyEntries, account: &str, key: &[u8; 32]) -> Result<(), String> {
    entries.write(account, key)?;
    if entries.read(account)? != Some(*key) {
        return Err("keychain master key read-back did not match".to_string());
    }
    Ok(())
}

/// Where the key displaced from `account` is kept.
fn previous_account(account: &str, check: &str) -> String {
    format!("{account}:previous-{}", &check[..16])
}

/// Writes `key` to `account`, first copying a different key found there to an
/// entry of its own. An entry that cannot be read is never overwritten.
fn replace_entry(entries: &dyn KeyEntries, account: &str, key: &[u8; 32]) -> Result<(), String> {
    if let Some(old) = entries.read(account)?.filter(|old| old != key) {
        let check = master_key_guard::key_check_value(&old);
        write_verified(entries, &previous_account(account, &check), &old)?;
    }
    write_verified(entries, account, key)
}

/// The accounts that hold a profile's key: its own, then the canonical alias.
fn profile_key_accounts(profile_dir: &Path) -> Vec<String> {
    let account = profile_account(profile_dir);
    #[cfg(desktop)]
    let alias = canonical_keyring_account(profile_dir).filter(|alias| *alias != account);
    #[cfg(mobile)]
    let alias: Option<String> = None;
    std::iter::once(account).chain(alias).collect()
}

/// What a profile's key accounts held before a key was installed over them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyRollback {
    /// Check value of the installed key.
    installed: String,
    /// Account and the check value of what it held, if anything.
    accounts: Vec<(String, Option<String>)>,
}

/// Persist the result before [`install_planned_key`].
pub fn plan_key_install(
    entries: &dyn KeyEntries,
    profile_dir: &Path,
    key: &[u8; 32],
) -> Result<KeyRollback, String> {
    let mut accounts = Vec::new();
    for (index, account) in profile_key_accounts(profile_dir).into_iter().enumerate() {
        match entries.read(&account) {
            Ok(held) => accounts.push((
                account,
                held.map(|key| master_key_guard::key_check_value(&key)),
            )),
            Err(error) if index == 0 => return Err(error),
            // An unreadable alias is never overwritten, so needs no rollback.
            Err(_) => {}
        }
    }
    Ok(KeyRollback {
        installed: master_key_guard::key_check_value(key),
        accounts,
    })
}

/// Puts back what an install displaced; accounts it never reached stay as they
/// are. Safe to repeat. Call with [`lock_profile_keys`] held.
pub fn roll_back_key_install(
    entries: &dyn KeyEntries,
    rollback: &KeyRollback,
) -> Result<(), String> {
    for (account, previous) in &rollback.accounts {
        let installed = entries
            .read(account)?
            .is_some_and(|key| master_key_guard::key_check_value(&key) == rollback.installed);
        if !installed || previous.as_ref() == Some(&rollback.installed) {
            continue;
        }
        match previous {
            Some(check) => {
                let old = entries
                    .read(&previous_account(account, check))?
                    .ok_or("the replaced master key is not in the keychain")?;
                write_verified(entries, account, &old)?;
            }
            None => {
                entries.delete(account)?;
                // macOS reports a refused delete as done.
                if entries.read(account)?.is_some() {
                    return Err("the installed master key is still in the keychain".to_string());
                }
            }
        }
    }
    Ok(())
}

/// Writes `key` to the planned accounts and no others: only those can be
/// rolled back. The first is the profile's own, an alias is best effort.
pub fn install_planned_key(
    entries: &dyn KeyEntries,
    plan: &KeyRollback,
    key: &[u8; 32],
) -> Result<(), String> {
    for (index, (account, _)) in plan.accounts.iter().enumerate() {
        match replace_entry(entries, account, key) {
            Ok(()) => {}
            Err(error) if index == 0 => return Err(error),
            Err(error) => tracing::warn!(%error, "keychain alias not updated"),
        }
    }
    Ok(())
}

/// Makes `key` this profile's stored key; what it displaces stays retrievable.
/// Call with [`lock_profile_keys`] held.
pub fn replace_profile_key(
    entries: &dyn KeyEntries,
    profile_dir: &Path,
    key: &[u8; 32],
) -> Result<(), String> {
    let account = profile_account(profile_dir);
    replace_entry(entries, &account, key)?;
    #[cfg(desktop)]
    if let Some(alias) = canonical_keyring_account(profile_dir).filter(|alias| *alias != account) {
        if let Err(err) = replace_entry(entries, &alias, key) {
            tracing::warn!(%err, "keychain alias not updated");
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod memory {
    use std::{collections::HashMap, sync::Mutex};

    type WriteHook = Box<dyn Fn(&str) + Send>;

    /// A stand-in for the OS store. `broken` makes one account unreadable,
    /// `read_only` refuses every write, `keep_on_delete` drops deletes,
    /// `volatile` loses one account's writes at the next restart and
    /// `after_write` injects failures.
    #[derive(Default)]
    pub(crate) struct MemoryEntries {
        pub(crate) entries: Mutex<HashMap<String, [u8; 32]>>,
        pub(crate) broken: Mutex<Option<String>>,
        /// An account the system would have to ask about.
        pub(crate) asks: Mutex<Option<String>>,
        pub(crate) read_only: std::sync::atomic::AtomicBool,
        pub(crate) after_write: Mutex<Option<WriteHook>>,
        pub(crate) keep_on_delete: std::sync::atomic::AtomicBool,
        pub(crate) volatile: Mutex<Option<String>>,
        lost: Mutex<HashMap<String, Option<[u8; 32]>>>,
        restarts: std::sync::atomic::AtomicUsize,
    }

    impl MemoryEntries {
        pub(crate) fn restart(&self) {
            self.restarts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut entries = self.entries.lock().unwrap();
            for (account, persisted) in self.lost.lock().unwrap().drain() {
                match persisted {
                    Some(key) => entries.insert(account, key),
                    None => entries.remove(&account),
                };
            }
            *self.volatile.lock().unwrap() = None;
        }
    }

    impl super::KeyEntries for MemoryEntries {
        fn read(&self, account: &str) -> Result<Option<[u8; 32]>, String> {
            if self.broken.lock().unwrap().as_deref() == Some(account) {
                return Err("unreadable".into());
            }
            if self.asks.lock().unwrap().as_deref() == Some(account) {
                return Err(crate::utils::keychain_gate::KEYCHAIN_PROMPT_PENDING.into());
            }
            Ok(self.entries.lock().unwrap().get(account).copied())
        }

        fn write(&self, account: &str, key: &[u8; 32]) -> Result<(), String> {
            if self.read_only.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("keychain locked".into());
            }
            let replaced = self.entries.lock().unwrap().insert(account.into(), *key);
            if self.volatile.lock().unwrap().as_deref() == Some(account) {
                self.lost
                    .lock()
                    .unwrap()
                    .entry(account.into())
                    .or_insert(replaced);
            }
            if let Some(hook) = self.after_write.lock().unwrap().as_ref() {
                hook(account);
            }
            Ok(())
        }

        fn session(&self) -> String {
            self.restarts
                .load(std::sync::atomic::Ordering::SeqCst)
                .to_string()
        }

        fn delete(&self, account: &str) -> Result<(), String> {
            if self
                .keep_on_delete
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(());
            }
            self.entries.lock().unwrap().remove(account);
            Ok(())
        }

        /// The profile entry, judged against the database like the loader does.
        fn live_key(&self, profile_dir: &std::path::Path) -> super::LiveKey {
            match self.read(&super::profile_account(profile_dir)) {
                Err(_) => super::LiveKey::Unavailable,
                Ok(Some(key))
                    if super::master_key_guard::admit(profile_dir, Some(&key)).is_ok() =>
                {
                    super::LiveKey::Available(key)
                }
                Ok(_) => super::LiveKey::Missing,
            }
        }
    }
}

/// Keeps a backup's key until its database is swapped in. Every staging gets
/// an account of its own, so a failed one cannot disturb an earlier one.
pub fn stage_restore_key(
    entries: &dyn KeyEntries,
    profile_dir: &Path,
    id: &str,
    key: &[u8; 32],
) -> Result<String, String> {
    let account = format!("{}:restore-pending-{id}", profile_account(profile_dir));
    if let Err(error) = write_verified(entries, &account, key) {
        discard_restore_key(entries, &account);
        return Err(error);
    }
    Ok(account)
}

pub fn discard_restore_key(entries: &dyn KeyEntries, account: &str) {
    if let Err(err) = entries.delete(account) {
        tracing::warn!(%err, "staged restore key not removed from the keychain");
    }
}

/// Makes `key` the process's master key after a reset. Only takes effect while
/// no key is cached, which is the state a reset starts from.
pub fn install_master_key(key: [u8; 32]) {
    let _ = MASTER_KEY.load(|| Ok(key));
}

#[cfg(desktop)]
fn plaintext_fallback_allowed() -> bool {
    std::env::var("SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK").is_ok_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off" | ""
        )
    })
}

/// Point `keyring-core` at the platform's own secure store.
///
/// Unlike desktop `keyring`, `keyring-core` ships no backend of its own — the
/// Android Keystore and the iOS Keychain are registered here, once, before the
/// first entry is opened.
#[cfg(mobile)]
fn initialize_mobile_keyring() -> Result<(), String> {
    use std::sync::OnceLock;
    static INITIALIZED: OnceLock<Result<(), String>> = OnceLock::new();

    INITIALIZED
        .get_or_init(|| {
            #[cfg(target_os = "android")]
            {
                let store = android_native_keyring_store::Store::new()
                    .map_err(|err| format!("Android Keystore unavailable: {err}"))?;
                keyring_core::set_default_store(store);
            }
            #[cfg(target_os = "ios")]
            {
                let store = apple_native_keyring_store::protected::Store::new()
                    .map_err(|err| format!("iOS Keychain unavailable: {err}"))?;
                keyring_core::set_default_store(store);
            }
            Ok(())
        })
        .clone()
}

/// Master key on mobile, with no file fallback.
///
/// Desktop retains existing fallback files when the keychain is unreachable;
/// creating a new plaintext key requires explicit opt-in. On a phone the OS store is
/// always available, and app-private storage is not a place to keep the key
/// that protects every stored mail password — so an error stays an error.
#[cfg(mobile)]
fn load_or_create_mobile_master_key(profile_dir: &Path) -> Result<[u8; 32], String> {
    initialize_mobile_keyring()?;
    let entry = keyring_core::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| err.to_string())?;

    match entry.get_secret() {
        Ok(bytes) => {
            let key = decode_raw_key_material(&bytes)?;
            master_key_guard::admit(profile_dir, Some(&key))?;
            Ok(key)
        }
        Err(keyring_core::Error::NoEntry) => {
            // A cleared keystore must not silently replace the key of a populated database.
            master_key_guard::admit(profile_dir, None)?;
            let key = random_bytes::<32>()?;
            entry.set_secret(&key).map_err(|err| err.to_string())?;
            Ok(key)
        }
        Err(err) => Err(format!("native credential store unavailable: {err}")),
    }
}

#[cfg(mobile)]
fn decode_raw_key_material(bytes: &[u8]) -> Result<[u8; 32], String> {
    if bytes.len() != 32 {
        return Err("invalid master key length".to_string());
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(bytes);
    Ok(out)
}

#[cfg(desktop)]
fn load_master_key_from_keychain() -> Result<Option<[u8; 32]>, String> {
    load_keychain_account(KEYRING_ACCOUNT)
}

/// The account for the canonical spelling of the profile path, when it exists.
#[cfg(desktop)]
fn canonical_keyring_account(profile_dir: &Path) -> Option<String> {
    std::fs::canonicalize(profile_dir)
        .ok()
        .map(|path| profile_keyring_account(&path))
}

#[cfg(desktop)]
fn profile_keyring_account(profile_dir: &Path) -> String {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hash.update(profile_dir.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        for unit in profile_dir.as_os_str().encode_wide() {
            hash.update(unit.to_le_bytes());
        }
    }
    format!(
        "{KEYRING_ACCOUNT}:{}",
        crate::utils::hex::lower_hex(&hash.finalize())
    )
}

#[cfg(desktop)]
fn load_keychain_account(account: &str) -> Result<Option<[u8; 32]>, String> {
    GATE.read_key(account, || read_os_entry(account))
}

/// The shared entry may belong to another installation: it is read only when
/// the database holds ciphertext it might open.
#[cfg(desktop)]
fn shared_if_sealed(
    profile_dir: &Path,
    shared: impl FnOnce() -> Result<Option<[u8; 32]>, String>,
) -> Result<Option<[u8; 32]>, String> {
    if master_key_guard::holds_ciphertext(profile_dir)? {
        shared()
    } else {
        Ok(None)
    }
}

/// A restored key that has not reached the profile's entry may be the only one
/// left, so it is tried before the shared entry.
#[cfg(desktop)]
fn staged_or_shared(
    staged: &[String],
    read: impl Fn(&str) -> Result<Option<[u8; 32]>, String>,
    guard: &impl Fn(Option<&[u8; 32]>) -> Result<(), String>,
    shared: impl FnOnce() -> Result<Option<[u8; 32]>, String>,
) -> Result<Option<[u8; 32]>, String> {
    for account in staged {
        if let Some(key) = read(account)? {
            if admits(guard, &key, &mut false)? {
                return Ok(Some(key));
            }
        }
    }
    shared()
}

#[cfg(desktop)]
fn read_os_entry(account: &str) -> Result<Option<[u8; 32]>, KeychainFailure> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, account).map_err(KeychainFailure::other)?;
    match entry.get_password() {
        Ok(encoded) => decode_key_material(&encoded)
            .map(Some)
            .map_err(KeychainFailure::other),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(KeychainFailure::keyring(&err)),
    }
}

/// Writes the alias only where it is absent or already holds `key`; a different
/// working key there is left alone.
#[cfg(desktop)]
fn store_alias_if_free(alias: &str, key: &[u8; 32]) {
    match load_keychain_account(alias) {
        Ok(None) => {
            let _ = store_keychain_account(alias, key);
        }
        Ok(Some(existing)) if existing == *key => {}
        Ok(Some(_)) => tracing::warn!("keychain alias holds a different key; not overwritten"),
        Err(err) => tracing::warn!(%err, "keychain alias unreadable; not written"),
    }
}

/// Copies `key` into the keychain only where nothing else lives: a different key
/// already stored there stays (the caller keeps its own copy too). Err means not
/// migrated; Ok means the keychain now holds `key`.
#[cfg(desktop)]
fn migrate_into_keychain(
    key: &[u8; 32],
    load: &mut impl FnMut() -> Result<Option<[u8; 32]>, String>,
    store: &mut impl FnMut(&[u8; 32]) -> Result<(), String>,
) -> Result<(), String> {
    match load()? {
        Some(existing) if existing == *key => Ok(()),
        Some(_) => Err("keychain holds a different key; not overwritten".to_string()),
        None => store(key).and_then(|()| verify_keychain_key(key, load())),
    }
}

#[cfg(desktop)]
fn store_keychain_account(account: &str, key: &[u8; 32]) -> Result<(), String> {
    GATE.change(account, Access::Write, || {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .and_then(|entry| entry.set_password(&STANDARD.encode(key)))
            .map_err(|err| KeychainFailure::keyring(&err))
    })
}

#[cfg(desktop)]
fn delete_keychain_account(account: &str) -> Result<(), String> {
    GATE.change(account, Access::Delete, || {
        let entry =
            keyring::Entry::new(KEYRING_SERVICE, account).map_err(KeychainFailure::other)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(KeychainFailure::keyring(&err)),
        }
    })
}

/// Whether the guard accepts `key`. A rejection is remembered, not returned:
/// the next candidate may be the right one. Only a failed probe is an error.
#[cfg(desktop)]
fn admits(
    guard: &impl Fn(Option<&[u8; 32]>) -> Result<(), String>,
    key: &[u8; 32],
    rejected: &mut bool,
) -> Result<bool, String> {
    match guard(Some(key)) {
        Ok(()) => Ok(true),
        Err(error) if error == master_key_guard::CREDENTIAL_KEY_MISSING => {
            *rejected = true;
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Tries every place a key may live (fallback file, profile keychain entry,
/// other path spelling) before judging the key lost. The shared legacy entry may
/// belong to another installation, so it is read only when the database holds
/// something none of those open. `guard` is given `Some(key)` for a key found
/// somewhere, which must open the database, and `None` before a key is minted,
/// which needs an unsealed one. A store that cannot be read is "unavailable",
/// never "lost", and once the user is asked about one entry no other is tried.
#[cfg(desktop)]
fn load_desktop_master_key(
    profile_dir: &Path,
    mut load: impl FnMut() -> Result<Option<[u8; 32]>, String>,
    mut store: impl FnMut(&[u8; 32]) -> Result<(), String>,
    alias: impl FnOnce() -> Result<Option<[u8; 32]>, String>,
    legacy: impl FnOnce() -> Result<Option<[u8; 32]>, String>,
    allow_plaintext: bool,
    guard: impl Fn(Option<&[u8; 32]>) -> Result<(), String>,
) -> Result<[u8; 32], String> {
    let mut rejected = false;
    let mut unavailable: Option<String> = None;

    // The existing file is authoritative until its migration is verified.
    match load_existing_file_master_key(profile_dir) {
        Ok(Some(key)) => {
            if admits(&guard, &key, &mut rejected)? {
                let migrated = migrate_into_keychain(&key, &mut load, &mut store);
                match migrated {
                    Ok(()) => {
                        if let Err(err) = std::fs::remove_file(master_key_file_path(profile_dir)) {
                            tracing::warn!(%err, "verified key migration could not remove plaintext file");
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, "keychain migration failed; retaining existing file key")
                    }
                }
                return Ok(key);
            }
        }
        Ok(None) => {}
        Err(error) => unavailable = Some(error),
    }
    match load() {
        Ok(Some(key)) => {
            if admits(&guard, &key, &mut rejected)? {
                return Ok(key);
            }
        }
        Ok(None) => {}
        Err(error) if is_keychain_access_error(&error) => return Err(error),
        Err(error) => unavailable = unavailable.or(Some(error)),
    }
    let mut adopted = None;
    match alias() {
        Ok(Some(key)) => {
            if admits(&guard, &key, &mut rejected)? {
                adopted = Some(key);
            }
        }
        Ok(None) => {}
        Err(error) if is_keychain_access_error(&error) => return Err(error),
        Err(error) => unavailable = unavailable.or(Some(error)),
    }
    // Nothing sealed means nothing to recover.
    let sealed = || match guard(None) {
        Ok(()) => Ok(false),
        Err(error) if error == master_key_guard::CREDENTIAL_KEY_MISSING => Ok(true),
        Err(error) => Err(error),
    };
    if adopted.is_none() && sealed()? {
        match legacy() {
            Ok(Some(key)) => {
                if admits(&guard, &key, &mut rejected)? {
                    adopted = Some(key);
                }
            }
            Ok(None) => {}
            Err(error) if is_keychain_access_error(&error) => return Err(error),
            Err(error) => unavailable = unavailable.or(Some(error)),
        }
    }

    if let Some(key) = adopted {
        // It authenticated: use it now, and retry the copy at a later start.
        if let Err(err) = migrate_into_keychain(&key, &mut load, &mut store) {
            tracing::warn!(%err, "adopted key not copied to the profile keychain entry");
        }
        return Ok(key);
    }
    let outcome = if let Some(error) = unavailable {
        Err(error)
    } else if rejected {
        return Err(master_key_guard::CREDENTIAL_KEY_MISSING.to_string());
    } else {
        // Nothing found anywhere: only a database with nothing sealed may mint.
        guard(None)?;
        let key = random_bytes::<32>()?;
        store(&key)
            .and_then(|()| verify_keychain_key(&key, load()))
            .map(|()| key)
    };
    let failure = match outcome {
        Ok(key) => return Ok(key),
        Err(err) => err,
    };
    // A refused read or write may leave the key in the keychain: no second one in a file.
    if failure == master_key_guard::CREDENTIAL_KEY_MISSING || is_keychain_access_error(&failure) {
        return Err(failure);
    }
    if allow_plaintext {
        tracing::warn!(%failure, "keychain unavailable; explicit plaintext fallback enabled");
        match guard(None) {
            Ok(()) => return create_file_master_key(profile_dir),
            // The key may still be in the store that failed: not a lost key.
            Err(error) if error == master_key_guard::CREDENTIAL_KEY_MISSING => {}
            Err(error) => return Err(error),
        }
    }
    Err(format!(
        "system keychain unavailable: {failure}; refusing to write a plaintext master key. \
         Make the keychain reachable or set SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK=1 to opt in."
    ))
}

#[cfg(desktop)]
fn verify_keychain_key(
    expected: &[u8; 32],
    actual: Result<Option<[u8; 32]>, String>,
) -> Result<(), String> {
    if actual? != Some(*expected) {
        return Err("keychain master key read-back did not match".to_string());
    }
    Ok(())
}

#[cfg(desktop)]
fn master_key_file_path(profile_dir: &Path) -> std::path::PathBuf {
    profile_dir.join("pgp-master-key-v1")
}

/// Reads a previously created fallback key, if one exists. Returns `Ok(None)`
/// when no fallback key was ever written — the caller then decides whether
/// creating one is acceptable.
#[cfg(desktop)]
fn load_existing_file_master_key(profile_dir: &Path) -> Result<Option<[u8; 32]>, String> {
    let key_path = master_key_file_path(profile_dir);
    let encoded = match std::fs::read_to_string(&key_path) {
        Ok(encoded) => encoded,
        // Only a missing file is "no key"; anything else is unreadable.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "fallback credential key {}: {err}",
                key_path.display()
            ))
        }
    };
    // A key written by an older build went through `fs::write` and may still
    // carry the umask default; narrow it on the way past.
    restrict_fallback_key_permissions(&key_path);
    decode_key_material(encoded.trim())
        .map_err(|err| format!("fallback credential key {}: {err}", key_path.display()))
        .map(Some)
}

/// Every key file a profile may hold (`MASTER_KEY_FILES`), read directly.
fn profile_key_files(profile_dir: &Path) -> Vec<Result<Option<[u8; 32]>, String>> {
    crate::db::MASTER_KEY_FILES
        .iter()
        .map(|name| {
            let path = profile_dir.join(name);
            match std::fs::read_to_string(&path) {
                Ok(encoded) => decode_key_material(encoded.trim())
                    .map(Some)
                    .map_err(|err| format!("credential key file {}: {err}", path.display())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(format!("credential key file {}: {err}", path.display())),
            }
        })
        .collect()
}

/// Creates and persists a plaintext fallback master key. Only reachable when
/// the caller has already decided that writing it is acceptable (explicit
/// opt-out). The file gets owner-only permissions on Unix.
#[cfg(desktop)]
fn create_file_master_key(profile_dir: &Path) -> Result<[u8; 32], String> {
    let key_path = master_key_file_path(profile_dir);
    if let Some(parent) = key_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }

    let key = random_bytes::<32>()?;
    create_owner_only_file(&key_path, STANDARD.encode(key).as_bytes())?;
    tracing::warn!(
        path = %key_path.display(),
        "credential master key written as plaintext file fallback; \
         anyone with this file can decrypt stored passwords"
    );
    Ok(key)
}

/// Creates the fallback key file owner-only from the first byte.
///
/// `fs::write` applies the umask (0644 on most systems) and can only be
/// narrowed afterwards, so the key is world-readable for the length of a
/// `chmod` — and stays that way if the `chmod` fails. `create_new` also means
/// a second process racing for the same path loses instead of overwriting a
/// key that already protects stored credentials.
#[cfg(desktop)]
fn create_owner_only_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|err| format!("create {}: {err}", path.display()))?;
    file.write_all(contents)
        .and_then(|_| file.sync_all())
        .map_err(|err| format!("write {}: {err}", path.display()))
}

/// Owner-only permissions for a fallback key file an older build left behind.
/// New files get their mode at creation time instead.
#[cfg(desktop)]
fn restrict_fallback_key_permissions(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(
                path = %path.display(),
                %err,
                "could not restrict fallback key permissions to owner-only"
            );
        }
    }
}

fn decode_key_material(encoded: &str) -> Result<[u8; 32], String> {
    let bytes = STANDARD.decode(encoded).map_err(|err| err.to_string())?;
    if bytes.len() != 32 {
        return Err("invalid master key length".to_string());
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

#[cfg(all(test, desktop))]
mod plaintext_fallback_tests {
    use super::*;

    #[test]
    fn plaintext_fallback_requires_explicit_opt_in() {
        std::env::remove_var("SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK");
        assert!(!plaintext_fallback_allowed(), "unset must deny");

        for denied in ["", "0", "false", "no", "off"] {
            std::env::set_var("SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK", denied);
            assert!(!plaintext_fallback_allowed(), "`{denied}` must deny");
        }
        for allowed in ["1", "true", "yes"] {
            std::env::set_var("SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK", allowed);
            assert!(plaintext_fallback_allowed(), "`{allowed}` must allow");
        }
        std::env::remove_var("SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK");
    }
}

#[cfg(all(test, desktop, unix))]
mod fallback_key_file_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn fallback_key_file_is_created_with_0600() {
        let profile = tempfile::tempdir().expect("temp profile");
        create_file_master_key(profile.path()).expect("fallback key");

        let mode = std::fs::metadata(master_key_file_path(profile.path()))
            .expect("fallback key file")
            .permissions()
            .mode();

        assert_eq!(mode & 0o777, 0o600, "mode was {:o}", mode & 0o777);
    }

    #[test]
    fn an_existing_fallback_key_is_never_overwritten() {
        let profile = tempfile::tempdir().expect("temp profile");
        let first = create_file_master_key(profile.path()).expect("fallback key");

        let error = create_file_master_key(profile.path())
            .expect_err("a second create must not clobber the key");
        assert!(error.contains("create"), "{error}");

        let reloaded = load_existing_file_master_key(profile.path())
            .expect("readable")
            .expect("present");
        assert_eq!(reloaded, first);
    }

    #[test]
    fn a_legacy_world_readable_key_is_narrowed_on_load() {
        let profile = tempfile::tempdir().expect("temp profile");
        let path = master_key_file_path(profile.path());
        std::fs::write(&path, STANDARD.encode([3_u8; 32])).expect("legacy key file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("legacy permissions");

        load_existing_file_master_key(profile.path())
            .expect("readable")
            .expect("present");

        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "mode was {:o}", mode & 0o777);
    }
}

#[cfg(test)]
mod wrapped_export_tests {
    use super::*;

    fn write_legacy_key(dir: &Path, key: &[u8; 32]) {
        std::fs::write(
            dir.join(crate::db::MASTER_KEY_FILES[0]),
            STANDARD.encode(key),
        )
        .expect("legacy key file");
    }

    #[test]
    fn new_exports_require_twelve_unicode_characters() {
        for short in ["x", "elevenchars", "😀😀😀😀😀😀"] {
            assert_eq!(
                wrap_master_key(&[42; 32], short).unwrap_err(),
                BACKUP_PASSPHRASE_TOO_SHORT
            );
        }
        assert!(validate_backup_passphrase("😀😀😀😀😀😀😀😀😀😀😀😀").is_ok());
    }

    #[test]
    fn excessive_or_invalid_costs_are_rejected_before_key_derivation() {
        for (m, t, p) in [
            (u32::MAX, 2, 1),
            (19 * 1024, u32::MAX, 1),
            (19 * 1024, 2, u32::MAX),
            (0, 2, 1),
            (19 * 1024, 0, 1),
        ] {
            let value = format!(
                "wrapped:v1:{m}:{t}:{p}:{}:enc:v2:unused",
                STANDARD.encode([1; 16])
            );
            assert_eq!(
                unwrap_master_key(&value, Some("x")).unwrap_err(),
                "invalid key derivation parameters"
            );
        }
    }

    /// Wrapped keys written by argon2 0.5.3, the version that produced every
    /// backup in the field. An Argon2 update that changes the derivation, the
    /// AAD or the envelope makes these unreadable, which is a data break, not
    /// a test to regenerate.
    #[test]
    fn backups_wrapped_by_argon2_0_5_still_unwrap() {
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let current = "wrapped:v1:65536:3:1:mGpcifGeAGjNHTnAXqIUCA==:enc:v2:mT522F6JLuh6Dkra:iVyRmM5NHv6V3RFYAW7ryoSqJBgcza12jm57HHykb6kDBU5RZUhij2slRcsgaPQwSPJGXouTA01I3rXU";
        let legacy = "wrapped:v1:19456:2:1:CQkJCQkJCQkJCQkJCQkJCQ==:enc:v2:qdkrwcAwEx3Enz8H:np4OTpfh57wxs5a4zse/YzLP40p/yokvcV+jwI5zqbIkyPPGlBWk0uNQ5BRxkVPSkY+oUskD+SHf2Qvf";
        for wrapped in [current, legacy] {
            assert_eq!(
                unwrap_master_key(wrapped, Some("fixture passphrase")).unwrap(),
                key
            );
            assert_eq!(
                unwrap_master_key(wrapped, Some("wrong passphrase")).unwrap_err(),
                BACKUP_PASSPHRASE_REJECTED
            );
        }
        let derived = derive_wrapping_key(
            "fixture passphrase",
            &[3_u8; 16],
            WRAP_M_COST,
            WRAP_T_COST,
            WRAP_P_COST,
        )
        .unwrap();
        assert_eq!(
            STANDARD.encode(derived),
            "zGgWW1pJKA500MCLObN2+Dh5Xnn6ozErK1WOAxJJwLs="
        );
    }

    #[test]
    fn old_costs_and_short_legacy_passphrases_remain_readable() {
        let key = [42; 32];
        let salt = [1; 16];
        let wrapping = derive_wrapping_key("x", &salt, 19 * 1024, 2, 1).unwrap();
        let sealed = encrypt_aead_with_key(
            &STANDARD.encode(key),
            &wrapping,
            SecretContext::wrapped_master_key(),
        )
        .unwrap();
        let wrapped = format!("wrapped:v1:19456:2:1:{}:{sealed}", STANDARD.encode(salt));
        assert_eq!(unwrap_master_key(&wrapped, Some("x")).unwrap(), key);
    }

    #[test]
    fn keychain_only_profile_exports_the_active_cached_key() {
        seed_master_key_for_tests();
        let profile = tempfile::tempdir().unwrap();
        let destination = tempfile::tempdir().unwrap();
        assert_eq!(
            export_master_key(
                profile.path(),
                destination.path(),
                Some("backup passphrase")
            )
            .unwrap(),
            1
        );
        assert_eq!(
            backup_master_keys(destination.path(), Some("backup passphrase")).unwrap(),
            vec![[7; 32]]
        );
        assert!(!profile.path().join(crate::db::MASTER_KEY_FILES[0]).exists());
    }

    #[test]
    fn wrapped_master_key_survives_export_and_import() {
        let key = [42_u8; 32];
        let wrapped = wrap_master_key(&key, "correct horse").expect("wrap");

        assert_eq!(
            unwrap_master_key(&wrapped, Some("correct horse")).unwrap(),
            key
        );
    }

    #[test]
    fn a_wrapped_export_holds_no_key_bytes() {
        let key = [42_u8; 32];
        let wrapped = wrap_master_key(&key, "correct horse").expect("wrap");

        assert!(!wrapped.contains(&STANDARD.encode(key)));
        assert!(!wrapped.contains(STANDARD.encode(key).trim_end_matches('=')));
    }

    #[test]
    fn a_wrong_passphrase_is_rejected_with_its_own_key() {
        let wrapped = wrap_master_key(&[42_u8; 32], "correct horse").expect("wrap");

        assert_eq!(
            unwrap_master_key(&wrapped, Some("wrong")).unwrap_err(),
            BACKUP_PASSPHRASE_REJECTED
        );
        assert_eq!(
            unwrap_master_key(&wrapped, None).unwrap_err(),
            BACKUP_PASSPHRASE_REQUIRED
        );
    }

    #[test]
    fn legacy_plain_key_file_is_still_importable() {
        let dir = tempfile::tempdir().expect("temp dir");
        let key = [9_u8; 32];
        write_legacy_key(dir.path(), &key);

        assert!(!backup_master_key_is_wrapped(dir.path()));
        assert_eq!(backup_master_keys(dir.path(), None).unwrap(), vec![key]);
    }

    #[test]
    fn a_wrapped_backup_needs_its_passphrase_before_anything_else() {
        let dir = tempfile::tempdir().expect("temp dir");
        let key = [9_u8; 32];
        std::fs::write(
            dir.path().join(crate::db::MASTER_KEY_FILES[0]),
            wrap_master_key(&key, "backup passphrase").expect("wrap"),
        )
        .expect("wrapped key file");

        assert!(backup_master_key_is_wrapped(dir.path()));
        assert_eq!(
            backup_master_keys(dir.path(), None).unwrap_err(),
            BACKUP_PASSPHRASE_REQUIRED
        );
        assert_eq!(
            backup_master_keys(dir.path(), Some("backup passphrase")).unwrap(),
            vec![key]
        );
    }
}

#[cfg(all(test, desktop))]
mod replace_key_tests {
    use super::{memory::MemoryEntries, profile_account, replace_profile_key, KeyEntries};

    #[cfg(unix)]
    #[test]
    fn an_install_touches_only_the_accounts_it_planned_to_roll_back() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let profile = directory.path().join("link");
        std::os::unix::fs::symlink(&target, &profile).unwrap();
        let alias = profile_account(&std::fs::canonicalize(&profile).unwrap());
        let entries = MemoryEntries::default();
        entries.write(&alias, &[1; 32]).unwrap();

        *entries.broken.lock().unwrap() = Some(alias.clone());
        let plan = super::plan_key_install(&entries, &profile, &[2; 32]).unwrap();
        *entries.broken.lock().unwrap() = None;
        super::install_planned_key(&entries, &plan, &[2; 32]).unwrap();

        assert_eq!(entries.read(&alias).unwrap(), Some([1; 32]));
        assert_eq!(
            entries.read(&profile_account(&profile)).unwrap(),
            Some([2; 32])
        );
    }

    #[test]
    fn replacing_a_profile_key_keeps_the_displaced_one_and_skips_unreadable_entries() {
        let profile = tempfile::tempdir().unwrap();
        let account = profile_account(profile.path());
        let entries = MemoryEntries::default();
        entries.write(&account, &[1; 32]).unwrap();

        replace_profile_key(&entries, profile.path(), &[2; 32]).unwrap();
        replace_profile_key(&entries, profile.path(), &[3; 32]).unwrap();
        // Repeating a replacement adds nothing and loses nothing.
        replace_profile_key(&entries, profile.path(), &[3; 32]).unwrap();

        assert_eq!(entries.read(&account).unwrap(), Some([3; 32]));
        let prefix = format!("{account}:previous-");
        let kept: Vec<_> = entries
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name.starts_with(&prefix))
            .map(|(_, key)| *key)
            .collect();
        assert!(kept.contains(&[1; 32]) && kept.contains(&[2; 32]));

        *entries.broken.lock().unwrap() = Some(account.clone());
        assert!(replace_profile_key(&entries, profile.path(), &[4; 32]).is_err());
        assert_eq!(entries.entries.lock().unwrap()[&account], [3; 32]);
    }
}

#[cfg(all(test, desktop))]
mod desktop_store_tests {
    #[cfg(unix)]
    #[test]
    fn profile_accounts_match_the_macos_script_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/profile-keyring-accounts.json"
        ))
        .unwrap();
        for vector in vectors.as_array().unwrap() {
            assert_eq!(
                super::profile_keyring_account(std::path::Path::new(
                    vector["path"].as_str().unwrap()
                )),
                vector["account"].as_str().unwrap()
            );
        }
    }

    #[test]
    fn automatic_backup_reads_its_snapshot_without_changing_the_active_key() {
        let backup = tempfile::tempdir().unwrap();
        let account = super::profile_keyring_account(backup.path());
        std::fs::write(backup.path().join(super::LOCAL_BACKUP_KEY_MARKER), &account).unwrap();
        assert_eq!(super::backup_master_key_count(backup.path()), 1);
        assert_eq!(
            super::local_backup_master_key(backup.path(), |requested| {
                assert_eq!(requested, account);
                Ok(Some([42; 32]))
            })
            .unwrap(),
            Some([42; 32])
        );
        assert!(super::local_backup_master_key(backup.path(), |_| Ok(None)).is_err());
        assert_eq!(
            super::local_backup_master_key(backup.path(), |_| Err("locked".into())).unwrap_err(),
            "backend.errors.restoreKeyUnavailable"
        );
        // A restore has to know when to explain the system's question.
        let pending = super::KEYCHAIN_PROMPT_PENDING;
        assert_eq!(
            super::local_backup_master_key(backup.path(), |_| Err(pending.into())).unwrap_err(),
            pending
        );
    }

    #[test]
    fn pruning_only_removes_the_backup_directories_own_key() {
        let backup = tempfile::tempdir().unwrap();
        let marker = backup.path().join(super::LOCAL_BACKUP_KEY_MARKER);
        let account = super::profile_keyring_account(backup.path());
        std::fs::write(&marker, &account).unwrap();
        super::remove_local_backup_master_key_with(backup.path(), |requested| {
            assert_eq!(requested, account);
            Ok(())
        })
        .unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(&marker, super::profile_keyring_account(other.path())).unwrap();
        assert!(
            super::remove_local_backup_master_key_with(backup.path(), |_| panic!(
                "must not delete another profile key"
            ))
            .is_err()
        );
    }

    #[test]
    fn automatic_backup_rejects_an_arbitrary_keychain_account() {
        let backup = tempfile::tempdir().unwrap();
        std::fs::write(
            backup.path().join(super::LOCAL_BACKUP_KEY_MARKER),
            "unrelated-account",
        )
        .unwrap();
        assert!(super::local_backup_master_key(backup.path(), |_| panic!(
            "must not access keychain"
        ))
        .is_err());
    }

    #[test]
    fn credential_tests_never_use_the_production_service() {
        assert_ne!(super::KEYRING_SERVICE, "satchel");
    }

    #[test]
    fn desktop_default_store_is_not_mock() {
        let entry = keyring::Entry::new("satchel-test-backend", "backend-selection").unwrap();
        assert!(!entry.get_credential().is::<keyring::mock::MockCredential>());
    }
}

#[cfg(all(test, desktop))]
mod desktop_migration_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn profiles_migrate_independent_file_keys_without_overwriting_each_other() {
        let directory = tempfile::tempdir().unwrap();
        let store = std::cell::RefCell::new(std::collections::HashMap::new());
        for (name, key) in [("stable", [1; 32]), ("daily", [2; 32])] {
            let profile = directory.path().join(name);
            std::fs::create_dir(&profile).unwrap();
            std::fs::write(master_key_file_path(&profile), STANDARD.encode(key)).unwrap();
            let account = profile_keyring_account(&profile);
            assert_eq!(
                load_desktop_master_key(
                    &profile,
                    || Ok(store.borrow().get(&account).copied()),
                    |key| {
                        store.borrow_mut().insert(account.clone(), *key);
                        Ok(())
                    },
                    || panic!("a file key needs no other spelling"),
                    || panic!("file migration must not replace the legacy shared key"),
                    false,
                    |_| Ok(())
                )
                .unwrap(),
                key
            );
        }
        assert_eq!(store.borrow().len(), 2);
        for (name, key) in [("stable", [1; 32]), ("daily", [2; 32])] {
            let profile = directory.path().join(name);
            let account = profile_keyring_account(&profile);
            assert_eq!(
                load_desktop_master_key(
                    &profile,
                    || Ok(store.borrow().get(&account).copied()),
                    |_| panic!("existing profile key must not be replaced"),
                    || panic!("existing profile needs no other spelling"),
                    || panic!("existing profile needs no legacy key"),
                    false,
                    |_| Ok(())
                )
                .unwrap(),
                key
            );
            assert!(!master_key_file_path(&profile).exists());
        }
    }

    #[test]
    fn legacy_keychain_only_profile_is_copied_into_the_profile_account() {
        let profile = tempfile::tempdir().unwrap();
        let stored = Cell::new(None);
        assert_eq!(
            load_desktop_master_key(
                profile.path(),
                || Ok(stored.get()),
                |key| {
                    stored.set(Some(*key));
                    Ok(())
                },
                || Ok(None),
                || Ok(Some([3; 32])),
                false,
                only([3; 32])
            )
            .unwrap(),
            [3; 32]
        );
        assert_eq!(stored.get(), Some([3; 32]));
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn missing_entry_mints_and_verifies_a_key_without_a_file() {
        let profile = tempfile::tempdir().unwrap();
        let stored = Cell::new(None);
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(stored.get()),
            |key| {
                stored.set(Some(*key));
                Ok(())
            },
            || Ok(None),
            || Ok(None),
            false,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(stored.get(), Some(key));
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn file_is_removed_only_after_a_matching_read_back() {
        let profile = tempfile::tempdir().unwrap();
        let key = create_file_master_key(profile.path()).unwrap();
        let stored = Cell::new(None);
        assert_eq!(
            load_desktop_master_key(
                profile.path(),
                || {
                    assert!(master_key_file_path(profile.path()).exists());
                    Ok(stored.get())
                },
                |value| {
                    stored.set(Some(*value));
                    Ok(())
                },
                || Ok(None),
                || Ok(None),
                false,
                |_| Ok(())
            )
            .unwrap(),
            key
        );
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn write_failure_read_failure_and_mismatch_keep_the_file_key() {
        for (read, write) in [
            (Ok(Some([5; 32])), Err("locked".to_string())),
            (Err("locked".to_string()), Ok(())),
            (Ok(Some([5; 32])), Ok(())),
            (Ok(None), Ok(())),
        ] {
            let profile = tempfile::tempdir().unwrap();
            let key = create_file_master_key(profile.path()).unwrap();
            assert_eq!(
                load_desktop_master_key(
                    profile.path(),
                    || read.clone(),
                    |_| write.clone(),
                    || Ok(None),
                    || Ok(None),
                    false,
                    |_| Ok(())
                )
                .unwrap(),
                key
            );
            assert_eq!(
                load_existing_file_master_key(profile.path()).unwrap(),
                Some(key)
            );
        }
    }

    #[test]
    fn fresh_install_with_unreachable_store_fails_closed() {
        let profile = tempfile::tempdir().unwrap();
        let result = load_desktop_master_key(
            profile.path(),
            || Err("locked".into()),
            |_| panic!("no write on inaccessible store"),
            || Ok(None),
            || Ok(None),
            false,
            |_| Ok(()),
        );
        assert!(result.unwrap_err().contains("refusing to write"));
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn failed_fresh_write_requires_explicit_file_opt_in() {
        for allowed in [false, true] {
            let profile = tempfile::tempdir().unwrap();
            let result = load_desktop_master_key(
                profile.path(),
                || Ok(None),
                |_| Err("write denied".into()),
                || Ok(None),
                || Ok(None),
                allowed,
                |_| Ok(()),
            );
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(master_key_file_path(profile.path()).exists(), allowed);
        }
    }

    fn refuse(_: Option<&[u8; 32]>) -> Result<(), String> {
        Err(master_key_guard::CREDENTIAL_KEY_MISSING.to_string())
    }

    #[test]
    fn a_missing_entry_never_mints_when_the_database_holds_secrets() {
        for allow_plaintext in [false, true] {
            let profile = tempfile::tempdir().unwrap();
            let result = load_desktop_master_key(
                profile.path(),
                || Ok(None),
                |_| panic!("no replacement key may be stored"),
                || Ok(None),
                || Ok(None),
                allow_plaintext,
                refuse,
            );
            assert_eq!(
                result.unwrap_err(),
                master_key_guard::CREDENTIAL_KEY_MISSING
            );
            assert!(!master_key_file_path(profile.path()).exists());
        }
    }

    #[test]
    fn plaintext_fallback_cannot_replace_a_key_the_database_still_needs() {
        let profile = tempfile::tempdir().unwrap();
        let result = load_desktop_master_key(
            profile.path(),
            || Err("locked".into()),
            |_| panic!("no write"),
            || Ok(None),
            || Ok(None),
            true,
            refuse,
        );
        // The key may still sit in the store that could not be read.
        let error = result.unwrap_err();
        assert_ne!(error, master_key_guard::CREDENTIAL_KEY_MISSING);
        assert!(error.contains("keychain unavailable"));
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn a_shared_legacy_key_is_only_adopted_when_the_guard_accepts_it() {
        let profile = tempfile::tempdir().unwrap();
        let result = load_desktop_master_key(
            profile.path(),
            || Ok(None),
            |_| panic!("a rejected key must not be stored"),
            || Ok(None),
            || Ok(Some([3; 32])),
            false,
            refuse,
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_retry_after_a_failed_startup_asks_the_profile_account() {
        let profile = tempfile::tempdir().unwrap();
        // The cache resets to empty after a failed load; the retry must load
        // through the remembered profile, never a shared account.
        assert!(
            key_for_remembered_profile(None, |_| panic!("no loader without a profile")).is_err()
        );
        let seen = std::cell::RefCell::new(None);
        let key = key_for_remembered_profile(Some(profile.path()), |dir| {
            *seen.borrow_mut() = Some(dir.to_path_buf());
            Ok([4; 32])
        })
        .unwrap();
        assert_eq!(key, [4; 32]);
        assert_eq!(seen.into_inner().as_deref(), Some(profile.path()));
    }

    #[test]
    fn the_canonical_spelling_is_a_second_account_for_the_same_directory() {
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        std::fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        {
            let link = directory.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_ne!(
                profile_keyring_account(&link),
                profile_keyring_account(&real)
            );
            assert_eq!(
                canonical_keyring_account(&link),
                canonical_keyring_account(&real)
            );
        }
        assert!(canonical_keyring_account(&real).is_some());
    }

    #[test]
    fn a_found_key_that_does_not_open_the_database_is_refused_and_never_migrated() {
        let profile = tempfile::tempdir().unwrap();
        // File key: not migrated into the keychain, not removed.
        let key = create_file_master_key(profile.path()).unwrap();
        let result = load_desktop_master_key(
            profile.path(),
            || Ok(None),
            |_| panic!("a rejected file key must not be stored"),
            || Ok(None),
            || Ok(None),
            false,
            refuse,
        );
        assert_eq!(
            result.unwrap_err(),
            master_key_guard::CREDENTIAL_KEY_MISSING
        );
        assert_eq!(
            load_existing_file_master_key(profile.path()).unwrap(),
            Some(key)
        );

        // Keychain key: neither returned nor replaced.
        let other = tempfile::tempdir().unwrap();
        let result = load_desktop_master_key(
            other.path(),
            || Ok(Some([5; 32])),
            |_| panic!("no write"),
            || Ok(None),
            || Ok(None),
            true,
            refuse,
        );
        assert_eq!(
            result.unwrap_err(),
            master_key_guard::CREDENTIAL_KEY_MISSING
        );
        assert!(!master_key_file_path(other.path()).exists());
    }

    #[test]
    fn the_guard_sees_every_found_key() {
        let profile = tempfile::tempdir().unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(Some([5; 32])),
            |_| panic!("no write"),
            || Ok(None),
            || Ok(None),
            false,
            |candidate| {
                seen.borrow_mut().push(candidate.copied());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(key, [5; 32]);
        assert_eq!(*seen.borrow(), vec![Some([5; 32])]);
    }

    fn only(good: [u8; 32]) -> impl Fn(Option<&[u8; 32]>) -> Result<(), String> {
        move |candidate| match candidate {
            Some(key) if *key == good => Ok(()),
            _ => Err(master_key_guard::CREDENTIAL_KEY_MISSING.to_string()),
        }
    }

    #[test]
    fn every_candidate_is_tried_before_the_key_is_called_lost() {
        // A stale fallback file and a stale profile entry; the older shared key is right.
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(
            master_key_file_path(profile.path()),
            STANDARD.encode([1; 32]),
        )
        .unwrap();
        let stored = Cell::new(Some([2; 32]));
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(stored.get()),
            |key| {
                stored.set(Some(*key));
                Ok(())
            },
            || Ok(Some([9; 32])),
            || Ok(Some([3; 32])),
            false,
            only([3; 32]),
        )
        .unwrap();
        assert_eq!(key, [3; 32]);
        // The rejected file key is left alone.
        assert!(master_key_file_path(profile.path()).exists());

        // The right key in the file wins over a stale keychain entry.
        let other = tempfile::tempdir().unwrap();
        std::fs::write(master_key_file_path(other.path()), STANDARD.encode([4; 32])).unwrap();
        let key = load_desktop_master_key(
            other.path(),
            || Ok(Some([2; 32])),
            |_| Ok(()),
            || Ok(None),
            || Ok(None),
            false,
            only([4; 32]),
        )
        .unwrap();
        assert_eq!(key, [4; 32]);
    }

    #[test]
    fn a_store_that_cannot_be_read_is_unavailable_not_lost() {
        let profile = tempfile::tempdir().unwrap();
        // The file key is wrong and the keychain errors: the real key may be there.
        std::fs::write(
            master_key_file_path(profile.path()),
            STANDARD.encode([1; 32]),
        )
        .unwrap();
        let error = load_desktop_master_key(
            profile.path(),
            || Err("keychain locked".into()),
            |_| panic!("no write"),
            || Ok(None),
            || Ok(None),
            false,
            only([3; 32]),
        )
        .unwrap_err();
        assert_ne!(error, master_key_guard::CREDENTIAL_KEY_MISSING);
        assert!(error.contains("keychain locked"));

        // A fallback file that cannot be decoded is unavailable too.
        let broken = tempfile::tempdir().unwrap();
        std::fs::write(master_key_file_path(broken.path()), "not a key").unwrap();
        let error = load_desktop_master_key(
            broken.path(),
            || Ok(None),
            |_| panic!("no write"),
            || Ok(None),
            || Ok(None),
            false,
            refuse,
        )
        .unwrap_err();
        assert_ne!(error, master_key_guard::CREDENTIAL_KEY_MISSING);
    }

    #[test]
    fn two_creators_end_with_one_key() {
        let profile = tempfile::tempdir().unwrap();
        let keychain = std::sync::Mutex::new(None::<[u8; 32]>);
        let load_once = || {
            let _lock = lock_profile_keys(profile.path()).unwrap();
            load_desktop_master_key(
                profile.path(),
                || Ok(*keychain.lock().unwrap()),
                |key| {
                    // A slow store makes an unserialised second creator mint too.
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    *keychain.lock().unwrap() = Some(*key);
                    Ok(())
                },
                || Ok(None),
                || Ok(None),
                false,
                // A found key is accepted, nothing sealed: minting is allowed.
                |_| Ok(()),
            )
            .unwrap()
        };
        let (first, second) = std::thread::scope(|scope| {
            let a = scope.spawn(load_once);
            let b = scope.spawn(load_once);
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(first, second);
        assert_eq!(*keychain.lock().unwrap(), Some(first));
    }

    #[test]
    fn migrating_a_file_key_never_overwrites_a_different_keychain_key() {
        // A legacy profile: one account sealed under the file key A, another under keychain key B.
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(
            master_key_file_path(profile.path()),
            STANDARD.encode([1; 32]),
        )
        .unwrap();
        let keychain = Cell::new(Some([2; 32]));
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(keychain.get()),
            |key| {
                keychain.set(Some(*key));
                Ok(())
            },
            || Ok(None),
            || Ok(None),
            false,
            |candidate| match candidate {
                Some(key) if *key == [1; 32] || *key == [2; 32] => Ok(()),
                _ => Err(master_key_guard::CREDENTIAL_KEY_MISSING.to_string()),
            },
        )
        .unwrap();
        assert_eq!(key, [1; 32]);
        assert_eq!(keychain.get(), Some([2; 32]));
        assert!(master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn an_adopted_key_is_used_even_when_the_copy_fails() {
        let profile = tempfile::tempdir().unwrap();
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(None),
            |_| Err("keychain write denied".into()),
            || Ok(None),
            || Ok(Some([3; 32])),
            false,
            only([3; 32]),
        )
        .unwrap();
        assert_eq!(key, [3; 32]);
    }

    /// A database holding one account sealed under `key`, judged like the real one.
    fn seal_database(profile: &Path, key: &[u8; 32]) {
        let config = encrypt_aead_with_key("{}", key, SecretContext::account_config("a")).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use sqlx::{ConnectOptions, Connection};
                let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(profile.join("satchel.db"))
                    .create_if_missing(true)
                    .connect()
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE accounts (id TEXT PRIMARY KEY, config TEXT)")
                    .execute(&mut conn)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO accounts (id, config) VALUES ('a', ?)")
                    .bind(config)
                    .execute(&mut conn)
                    .await
                    .unwrap();
                conn.close().await.unwrap();
            });
    }

    fn real_guard(profile: &Path) -> impl Fn(Option<&[u8; 32]>) -> Result<(), String> + '_ {
        |candidate| master_key_guard::admit(profile, candidate)
    }

    #[test]
    fn a_fresh_profile_never_reads_the_shared_entry() {
        for allow_plaintext in [false, true] {
            let profile = tempfile::tempdir().unwrap();
            let stored = Cell::new(None);
            let key = load_desktop_master_key(
                profile.path(),
                || Ok(stored.get()),
                |key| {
                    stored.set(Some(*key));
                    Ok(())
                },
                || Ok(None),
                || panic!("another installation's entry must not be read"),
                allow_plaintext,
                real_guard(profile.path()),
            )
            .unwrap();
            assert_eq!(stored.get(), Some(key));
        }
        // An unreachable store is no reason to go looking either.
        let profile = tempfile::tempdir().unwrap();
        let result = load_desktop_master_key(
            profile.path(),
            || Err("locked".into()),
            |_| panic!("no write"),
            || Ok(None),
            || panic!("another installation's entry must not be read"),
            false,
            real_guard(profile.path()),
        );
        assert!(result.unwrap_err().contains("locked"));
    }

    #[test]
    fn a_profile_sealed_by_the_shared_key_still_adopts_it() {
        let profile = tempfile::tempdir().unwrap();
        seal_database(profile.path(), &[3; 32]);
        let stored = Cell::new(None);
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(stored.get()),
            |key| {
                stored.set(Some(*key));
                Ok(())
            },
            || Ok(None),
            || Ok(Some([3; 32])),
            false,
            real_guard(profile.path()),
        )
        .unwrap();
        assert_eq!(key, [3; 32]);
        assert_eq!(stored.get(), Some([3; 32]));
        // From now on its own entry is enough.
        let key = load_desktop_master_key(
            profile.path(),
            || Ok(stored.get()),
            |_| panic!("no write"),
            || panic!("the own entry opens the database"),
            || panic!("the own entry opens the database"),
            false,
            real_guard(profile.path()),
        )
        .unwrap();
        assert_eq!(key, [3; 32]);
    }

    #[test]
    fn a_question_the_user_has_not_answered_stops_the_search() {
        for refusal in [KEYCHAIN_PROMPT_PENDING, KEYCHAIN_ACCESS_DENIED] {
            let profile = tempfile::tempdir().unwrap();
            seal_database(profile.path(), &[3; 32]);
            let own = load_desktop_master_key(
                profile.path(),
                || Err(refusal.to_string()),
                |_| panic!("no write"),
                || panic!("one question at a time"),
                || panic!("one question at a time"),
                true,
                real_guard(profile.path()),
            );
            // Not "lost": the key may be right behind the question.
            assert_eq!(own.unwrap_err(), refusal);
            let shared = load_desktop_master_key(
                profile.path(),
                || Ok(None),
                |_| panic!("no write"),
                || Ok(None),
                || Err(refusal.to_string()),
                true,
                real_guard(profile.path()),
            );
            assert_eq!(shared.unwrap_err(), refusal);
            assert!(!master_key_file_path(profile.path()).exists());
            assert_eq!(
                LiveKey::from_load(Err(refusal.to_string())),
                LiveKey::Unavailable
            );
            assert_eq!(
                key_for_remembered_profile(Some(profile.path()), |_| Err(refusal.to_string()))
                    .unwrap_err(),
                refusal
            );
        }
    }

    /// After a restore adopted a key, the staged entry may be the only copy.
    #[test]
    fn a_staged_copy_that_needs_permission_is_not_a_lost_key() {
        let profile = tempfile::tempdir().unwrap();
        seal_database(profile.path(), &[3; 32]);
        let staged = ["staged".to_string()];
        let load = |read: Result<Option<[u8; 32]>, String>| {
            let guard = real_guard(profile.path());
            load_desktop_master_key(
                profile.path(),
                || Ok(None),
                |_| Ok(()),
                || Ok(None),
                || staged_or_shared(&staged, |_| read.clone(), &guard, || Ok(None)),
                true,
                real_guard(profile.path()),
            )
        };

        assert_eq!(
            load(Err(KEYCHAIN_PROMPT_PENDING.into())).unwrap_err(),
            KEYCHAIN_PROMPT_PENDING
        );
        assert_eq!(load(Ok(Some([3; 32]))), Ok([3; 32]));
        // A staged key that opens nothing is passed over.
        assert_eq!(
            load(Ok(Some([4; 32]))).unwrap_err(),
            master_key_guard::CREDENTIAL_KEY_MISSING
        );
    }

    #[test]
    fn a_fingerprint_without_ciphertext_blocks_minting_but_reads_no_shared_entry() {
        let profile = tempfile::tempdir().unwrap();
        seal_database(profile.path(), &[3; 32]);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                use sqlx::{ConnectOptions, Connection};
                let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(profile.path().join("satchel.db"))
                    .connect()
                    .await
                    .unwrap();
                // The accounts are gone; the fingerprint stays.
                for statement in [
                    "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT)",
                    "DELETE FROM accounts",
                ] {
                    sqlx::query(statement).execute(&mut conn).await.unwrap();
                }
                sqlx::query("INSERT INTO app_settings VALUES ('credentials.key_check', ?)")
                    .bind(master_key_guard::key_check_value(&[3; 32]))
                    .execute(&mut conn)
                    .await
                    .unwrap();
                conn.close().await.unwrap();
            });
        assert!(!master_key_guard::holds_ciphertext(profile.path()).unwrap());

        let result = load_desktop_master_key(
            profile.path(),
            || Ok(None),
            |_| panic!("no new key beside the recorded fingerprint"),
            || Ok(None),
            || shared_if_sealed(profile.path(), || panic!("the shared entry was read")),
            true,
            real_guard(profile.path()),
        );

        assert_eq!(
            result.unwrap_err(),
            master_key_guard::CREDENTIAL_KEY_MISSING
        );
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn a_refused_call_while_creating_a_key_writes_no_second_one_to_a_file() {
        for refusal in [KEYCHAIN_PROMPT_PENDING, KEYCHAIN_ACCESS_DENIED] {
            for refused_write in [true, false] {
                let profile = tempfile::tempdir().unwrap();
                let mut reads = 0;
                let result = load_desktop_master_key(
                    profile.path(),
                    || {
                        reads += 1;
                        // The first read finds nothing; the check of the write is refused.
                        if reads == 1 {
                            Ok(None)
                        } else {
                            Err(refusal.to_string())
                        }
                    },
                    |_| {
                        if refused_write {
                            Err(refusal.to_string())
                        } else {
                            Ok(())
                        }
                    },
                    || Ok(None),
                    || Ok(None),
                    true,
                    real_guard(profile.path()),
                );

                assert_eq!(result.unwrap_err(), refusal);
                assert!(!master_key_file_path(profile.path()).exists());
            }
        }
    }

    /// A new profile on a system that asks before it stores: explain, Continue,
    /// and the key is written once, with no file beside it.
    #[test]
    fn a_new_key_is_written_after_the_user_agrees_to_the_question() {
        use crate::utils::keychain_gate::{InteractionSwitch, PromptGate};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Mutex;

        struct Switch(AtomicBool);
        impl InteractionSwitch for Switch {
            fn allowed(&self) -> Result<bool, i32> {
                Ok(self.0.load(Ordering::SeqCst))
            }
            fn set_allowed(&self, allowed: bool) -> Result<(), i32> {
                self.0.store(allowed, Ordering::SeqCst);
                Ok(())
            }
        }
        let switch: &'static Switch = Box::leak(Box::new(Switch(AtomicBool::new(true))));
        let gate = PromptGate::new(switch);
        let stored = Mutex::new(None);
        let profile = tempfile::tempdir().unwrap();
        let load_or_create = || {
            load_desktop_master_key(
                profile.path(),
                || gate.read_key("own", || Ok(*stored.lock().unwrap())),
                |key| {
                    gate.change("own", Access::Write, || {
                        if !switch.allowed().unwrap() {
                            return Err(KeychainFailure {
                                status: Some(-25308),
                                message: "interaction not allowed".into(),
                            });
                        }
                        *stored.lock().unwrap() = Some(*key);
                        Ok(())
                    })
                },
                || Ok(None),
                || Ok(None),
                true,
                real_guard(profile.path()),
            )
        };

        assert_eq!(load_or_create().unwrap_err(), KEYCHAIN_PROMPT_PENDING);
        assert_eq!(*stored.lock().unwrap(), None);
        gate.consent();
        let key = load_or_create().unwrap();

        assert_eq!(*stored.lock().unwrap(), Some(key));
        assert_eq!(load_or_create(), Ok(key));
        assert!(!master_key_file_path(profile.path()).exists());
    }

    #[test]
    fn every_listed_key_file_is_a_reset_candidate_and_only_not_found_is_absent() {
        let profile = tempfile::tempdir().unwrap();
        assert!(profile_key_files(profile.path())
            .into_iter()
            .all(|found| matches!(found, Ok(None))));
        std::fs::create_dir(profile.path().join("crypto")).unwrap();
        std::fs::write(
            profile.path().join("crypto/master.key"),
            STANDARD.encode([8; 32]),
        )
        .unwrap();
        let found: Vec<_> = profile_key_files(profile.path())
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        assert_eq!(found, vec![[8; 32]]);

        // A path that cannot be read is an error, not "absent".
        std::fs::create_dir(profile.path().join("pgp-master-key-v1")).unwrap();
        assert!(profile_key_files(profile.path())[0].is_err());
    }
}

/// Pins the stored `enc:v2` / `enc:v1` wire format: these vectors were produced
/// before the aes-gcm 0.11 upgrade and must keep decrypting byte for byte.
#[cfg(test)]
mod aead_format_tests {
    use super::*;

    const KEY: [u8; 32] = [0x42; 32];
    const NONCE: [u8; 12] = *b"satchel-nonc";
    const PLAIN: &str = "p\u{e4}ssw\u{f6}rd-\u{1f511}";

    /// `enc:v1` as written before AAD existed (empty AAD); production no longer emits it.
    fn seal_v1() -> String {
        let cipher = Aes256Gcm::new_from_slice(&KEY).unwrap();
        let ciphertext = cipher
            .encrypt(&Nonce::from(NONCE), PLAIN.as_bytes())
            .unwrap();
        format!(
            "{LEGACY_PREFIX}{}:{}",
            STANDARD.encode(NONCE),
            STANDARD.encode(ciphertext)
        )
    }

    // Produced by aes-gcm 0.10.3 for KEY, NONCE, PLAIN and the contexts below.
    const V2: &str = "enc:v2:c2F0Y2hlbC1ub25j:EnqQTF8InLXF1mzAurOg8FNvgh6kSISp/SfLjQfJAA==";
    const V1: &str = "enc:v1:c2F0Y2hlbC1ub25j:EnqQTF8InLXF1mzAurOg22vAgLZA/LU68hkGveiUXg==";

    #[test]
    fn stored_v2_ciphertext_still_decrypts() {
        let ctx = SecretContext::account_config("acct-1");
        assert_eq!(decrypt_with_key(V2, &KEY, ctx).unwrap(), PLAIN);
    }

    #[test]
    fn stored_v2_ciphertext_is_bound_to_its_row() {
        let other = SecretContext::account_config("acct-2");
        assert!(decrypt_with_key(V2, &KEY, other).is_err());
    }

    #[test]
    fn stored_v1_ciphertext_still_decrypts() {
        let ctx = SecretContext::account_config("acct-1");
        assert_eq!(decrypt_with_key(V1, &KEY, ctx).unwrap(), PLAIN);
    }

    #[test]
    fn same_inputs_still_produce_the_stored_ciphertext() {
        let ctx = SecretContext::account_config("acct-1");
        assert_eq!(seal_v2(PLAIN, &KEY, ctx, NONCE).unwrap(), V2);
        assert_eq!(seal_v1(), V1);
    }

    #[test]
    fn round_trip_with_the_production_encrypt_path() {
        let ctx = SecretContext::account_config("acct-1");
        let sealed = encrypt_aead_with_key(PLAIN, &KEY, ctx).unwrap();
        let ctx = SecretContext::account_config("acct-1");
        assert_eq!(decrypt_with_key(&sealed, &KEY, ctx).unwrap(), PLAIN);
    }
}
