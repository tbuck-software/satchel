//! Enforces that account credentials are never read or written raw.
//!
//! `accounts.config` holds IMAP/SMTP passwords and OAuth refresh tokens and is
//! encrypted at rest. There is no second path: every read must go through
//! `decrypt_account_config` and every write through `encrypt_account_config`.
//!
//! Missing one site does not corrupt data — the value simply arrives as
//! `enc:v1:...` and fails to parse — but it breaks that feature, possibly only
//! hours later when a token refresh runs.
//!
//! The first version of this test matched the literal string
//! `config FROM accounts` and therefore missed every query that aliases or
//! joins (`acc.config`, `a.config AS config`, a multi-line SELECT list). Ten
//! sites slipped through and broke mail sync on a real mailbox. It now matches
//! any query that mentions both the table and the column.
//!
//! The check is per function. A function that reads the column must itself
//! decrypt it, or be one of the few repository functions named below that
//! hand the value on still sealed; one that writes it must take a
//! `SealedConfig` or encrypt on the spot. Code after a test module is scanned
//! like any other: only `cfg(test)` items are skipped.

mod common;

use common::{enclosing_fn, function_spans, production_code};
use std::path::{Path, PathBuf};

fn source_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    // Both crates: the accessor and its callers were split across
    // `satchel-core` (sync, providers, OAuth) and this crate (commands).
    let mut files = Vec::new();
    walk(Path::new("src"), &mut files);
    walk(Path::new("../crates/satchel-core/src"), &mut files);
    files
}

/// Files allowed to touch the column directly.
fn is_exempt(path: &Path) -> bool {
    let name = path.to_string_lossy().replace('\\', "/");
    // The accessor itself, the schema bootstrap that seeds demo data, and
    // test-only modules (gated by `#[cfg(test)] mod` in their parent).
    name.ends_with("satchel-core/src/accounts.rs")
        || name.ends_with("commands/accounts.rs")
        || name.ends_with("db/mod.rs")
        // Re-seals placeholder configs under a freshly minted key that is not
        // the process key yet, so it cannot use the accessor.
        || name.ends_with("satchel-core/src/credentials_reset.rs")
        || name.ends_with("_tests.rs")
}

/// Files that hold only `#[cfg(test)]` code: fixtures seed throwaway
/// databases with plaintext rows on purpose.
fn is_test_only(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "tests.rs")
}

/// Functions that return `accounts.config` still sealed; their caller
/// decrypts. Named one by one: a new one is a deliberate edit here, and the
/// count below may only fall.
const SEALED_READERS: &[(&str, &str)] = &[
    // Loaders older than the repositories: the caller decrypts.
    ("sync/mailbox_sync.rs", "load"),
    ("sync/idle.rs", "load_account"),
    ("sync/idle.rs", "load_accounts"),
    ("utils/oauth/refresh.rs", "current_row"),
    ("utils/oauth/refresh.rs", "rejection_on_record"),
    ("db/accounts.rs", "connect_oauth_inner"),
    ("db/accounts.rs", "load_stored_oauth_account"),
    ("db/accounts.rs", "load_stored_oauth_account_in_transaction"),
    ("server_rules/remote/sync.rs", "execute"),
    (
        "sync/remote_mutations.rs",
        "grouped_refs_for_threads_with_kind",
    ),
    // Repositories moved out of the commands (ADR 0003): the command decrypts.
    ("db/accounts.rs", "active_account_config"),
    ("db/accounts.rs", "active_account_configs"),
    ("db/accounts.rs", "active_mail_account"),
    ("db/attachments.rs", "target"),
    ("db/messages.rs", "body_target"),
    ("db/messages.rs", "remote_source_target"),
    ("db/messages.rs", "account_of_message"),
    ("db/provider_labels.rs", "account_feature_row"),
    ("db/reply_context.rs", "outlook_list_header_target"),
    ("db/server_search.rs", "search_account"),
    ("db/server_search.rs", "fetch_account"),
    ("db/sources.rs", "for_update"),
    ("db/sources.rs", "notify_info"),
    ("db/sources.rs", "active_feeds"),
];

/// The most `SEALED_READERS` there may be. Lower it with every entry removed.
const MAX_SEALED_READERS: usize = 24;

const DECRYPTING: &[&str] = &[
    "decrypt_account_config",
    "provider_for_account",
    "access_token_from_account_config",
    "refresh_account_config",
];

const ENCRYPTING: &[&str] = &[
    "encrypt_account_config",
    "encrypt_oauth_config",
    "SealedConfig",
];

fn collapsed(text: &[char]) -> String {
    text.iter()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn match_positions(code: &[char], needle: &str) -> Vec<usize> {
    let needle: Vec<char> = needle.chars().collect();
    (0..code.len().saturating_sub(needle.len() - 1))
        .filter(|&i| code[i..i + needle.len()] == needle[..])
        .collect()
}

/// Positions of queries that read `accounts.config` in any shape:
/// `config FROM accounts`, `acc.config`, `a.config AS config`, a SELECT list
/// spread over several lines.
fn read_sites(code: &[char]) -> Vec<usize> {
    let mut sites = Vec::new();
    for table in ["FROM accounts", "JOIN accounts"] {
        for index in match_positions(code, table) {
            let start = index.saturating_sub(600);
            let window = collapsed(&code[start..index]);
            let Some(select) = window.rfind("SELECT") else {
                continue;
            };
            if window[select..].contains("config") {
                sites.push(index);
            }
        }
    }
    sites
}

/// Positions of statements that write `accounts.config`, however formatted.
fn write_sites(code: &[char]) -> Vec<usize> {
    let mut sites = Vec::new();
    for index in match_positions(code, "INSERT INTO accounts") {
        let end = (index + 700).min(code.len());
        if collapsed(&code[index..end]).contains("config") {
            sites.push(index);
        }
    }
    for index in match_positions(code, "UPDATE accounts") {
        let end = (index + 400).min(code.len());
        let text = collapsed(&code[index..end]);
        if text.contains("SET config") || text.contains("config = ?") {
            sites.push(index);
        }
    }
    sites
}

/// Functions in `source` that break the rule, as `name: reason`.
/// `sealed_reader` says whether a function may hand the column on sealed.
fn offenders(source: &str, sealed_reader: &dyn Fn(&str) -> bool) -> Vec<String> {
    let code: Vec<char> = production_code(source).chars().collect();
    let spans = function_spans(&code);
    let text = |from: usize, to: usize| code[from..to].iter().collect::<String>();
    let mut found = Vec::new();
    for site in read_sites(&code) {
        match enclosing_fn(&spans, site) {
            Some(span) => {
                let body = text(span.start, span.end);
                if !DECRYPTING.iter().any(|name| body.contains(name)) && !sealed_reader(&span.name)
                {
                    found.push(format!(
                        "{}: reads accounts.config without decrypting it",
                        span.name
                    ));
                }
            }
            None => found.push("<outside a function>: reads accounts.config".to_string()),
        }
    }
    for site in write_sites(&code) {
        match enclosing_fn(&spans, site) {
            Some(span) => {
                let signature = text(span.start, span.body_start);
                let body = text(span.body_start, span.end);
                let sealed = signature.contains("SealedConfig")
                    || ENCRYPTING.iter().any(|name| body.contains(name));
                if !sealed {
                    found.push(format!(
                        "{}: writes accounts.config without a SealedConfig or encrypt_account_config",
                        span.name
                    ));
                }
            }
            None => found.push("<outside a function>: writes accounts.config".to_string()),
        }
    }
    found.sort();
    found.dedup();
    found
}

fn relative(path: &Path) -> String {
    let name = path.to_string_lossy().replace('\\', "/");
    name.rsplit_once("src/")
        .map(|(_, tail)| tail.to_string())
        .unwrap_or(name)
}

#[test]
fn every_config_access_goes_through_the_accessor() {
    let mut problems = Vec::new();
    for path in source_files() {
        if is_exempt(&path) || is_test_only(&path) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = relative(&path);
        let allowed = |name: &str| {
            SEALED_READERS
                .iter()
                .any(|(f, n)| file.ends_with(f) && *n == name)
        };
        for offender in offenders(&raw, &allowed) {
            problems.push(format!("{file}: {offender}"));
        }
    }
    assert!(
        problems.is_empty(),
        "accounts.config must be read through satchel_core::accounts::decrypt_account_config \
         and written through SealedConfig / encrypt_account_config:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn every_sealed_reader_still_reads_the_column() {
    // A listed function that no longer reads accounts.config is a stale entry.
    for (file, name) in SEALED_READERS {
        let path = source_files()
            .into_iter()
            .find(|path| relative(path).ends_with(file))
            .unwrap_or_else(|| panic!("{file} is gone: drop it from SEALED_READERS"));
        let code: Vec<char> = production_code(&std::fs::read_to_string(path).unwrap())
            .chars()
            .collect();
        let spans = function_spans(&code);
        let reads = read_sites(&code)
            .into_iter()
            .filter_map(|site| enclosing_fn(&spans, site))
            .any(|span| span.name == *name);
        assert!(
            reads,
            "{file}::{name} no longer reads accounts.config: drop it from SEALED_READERS"
        );
    }
}

#[test]
fn the_exemption_list_stays_small() {
    // Every exemption is a place where credentials could leak back into
    // plaintext. Keep it deliberate.
    let exempt = source_files().iter().filter(|p| is_exempt(p)).count();
    // 10 = accounts.rs + db/mod.rs + credentials_reset.rs + commands/accounts.rs + six
    // `_tests.rs` fixture modules (the TLS pin tests seed accounts to hang pins on).
    assert!(
        exempt <= 10,
        "credential accessor exemption list has grown to {exempt} files"
    );
    assert!(
        SEALED_READERS.len() <= MAX_SEALED_READERS,
        "SEALED_READERS has grown to {}: a repository function that returns the \
         sealed config needs a reason, and the cap only falls",
        SEALED_READERS.len()
    );
}

fn nobody(_: &str) -> bool {
    false
}

#[test]
fn a_repository_writing_plain_json_is_refused() {
    let plain = r#"
pub async fn set_config(conn: &mut SqliteConnection, id: &str, config: &str) {
    sqlx::query("UPDATE accounts SET config = ? WHERE id = ?").bind(config).bind(id).execute(conn).await;
}
"#;
    assert_eq!(offenders(plain, &nobody).len(), 1);
    let sealed = r#"
pub async fn set_config(conn: &mut SqliteConnection, id: &str, config: &SealedConfig) {
    sqlx::query("UPDATE accounts SET config = ? WHERE id = ?").bind(config.as_str()).bind(id).execute(conn).await;
}
"#;
    assert!(offenders(sealed, &nobody).is_empty());
    let inserted = r#"
pub async fn add(conn: &mut SqliteConnection, config: &str) {
    sqlx::query("INSERT INTO accounts (id, config) VALUES (?, ?)").bind(config).execute(conn).await;
}
"#;
    assert_eq!(offenders(inserted, &nobody).len(), 1);
}

#[test]
fn a_function_reading_the_column_must_decrypt_or_be_listed() {
    let raw = r#"
pub async fn account(pool: &SqlitePool, id: &str) -> String {
    sqlx::query_scalar("SELECT config FROM accounts WHERE id = ?").bind(id).fetch_one(pool).await.unwrap()
}
"#;
    assert_eq!(offenders(raw, &nobody).len(), 1);
    assert!(offenders(raw, &|name| name == "account").is_empty());
    let decrypted = r#"
pub async fn account(pool: &SqlitePool, id: &str) -> AccountConfig {
    let raw: String = sqlx::query_scalar("SELECT a.config FROM messages m JOIN accounts a ON a.id = m.account_id").fetch_one(pool).await.unwrap();
    decrypt_account_config(id, &raw).unwrap()
}
"#;
    assert!(offenders(decrypted, &nobody).is_empty());
}

#[test]
fn code_after_a_test_module_is_scanned_too() {
    let source = r#"
pub fn before() {}
#[cfg(test)]
mod tests {
    fn fixture() { sqlx::query("SELECT config FROM accounts"); }
}
pub async fn after(pool: &SqlitePool) {
    sqlx::query("SELECT config FROM accounts").fetch_one(pool).await;
}
"#;
    let found = offenders(source, &nobody);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("after:"));
}

#[test]
fn the_sealed_type_has_no_public_constructor() {
    // `SealedConfig(..)` is private to the accessor module; the compile_fail
    // doctest on the type enforces it. This keeps the name from being aliased
    // into a plain string wrapper elsewhere.
    for path in source_files() {
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        let code = production_code(&raw);
        if relative(&path).ends_with("satchel-core/src/accounts.rs") {
            continue;
        }
        assert!(
            !code.contains("SealedConfig(") || code.contains("SealedConfig(..)"),
            "{path:?} builds a SealedConfig directly: use SealedConfig::seal"
        );
    }
}
