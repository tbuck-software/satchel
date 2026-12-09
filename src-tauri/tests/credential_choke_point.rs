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
//! The check is per function and per SQL statement. A function that reads the
//! column must itself decrypt it, or be one of the few functions named below
//! that hand the value on still sealed; one that writes it must take a
//! `SealedConfig` or encrypt on the spot. A statement is a string literal
//! with `{CONST}` placeholders filled in, or a `const` SQL string the
//! function uses, whitespace folded: nested subqueries and statements broken
//! over several lines do not hide anything. Code after a test module is
//! scanned like any other; only `cfg(test)` items are skipped, and a file named
//! `tests.rs` or `*_tests.rs` is skipped only where its parent declares it
//! under `cfg(test)`.

mod common;

use common::{
    blank_literals, declared_test_only, function_spans, production_code, string_consts,
    string_literals, tokens, FnSpan,
};
use std::collections::BTreeMap;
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
    // The accessor itself and the schema bootstrap that seeds demo data.
    name.ends_with("satchel-core/src/accounts.rs")
        || name.ends_with("commands/accounts.rs")
        || name.ends_with("db/mod.rs")
        // Re-seals placeholder configs under a freshly minted key that is not
        // the process key yet, so it cannot use the accessor.
        || name.ends_with("satchel-core/src/credentials_reset.rs")
}

/// A file that only looks like a test file by name is scanned unless its
/// parent module declares it under `cfg(test)`.
fn is_test_only(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    (name == "tests.rs" || name.ends_with("_tests.rs")) && declared_test_only(path)
}

/// Functions that return or pass on `accounts.config` still sealed. Named one
/// by one: a new one is a deliberate edit here, with the reason, and the
/// count below may only fall.
const SEALED_READERS: &[(&str, &str)] = &[
    // Hand the sealed value to `refresh_account_config`, which decrypts it.
    ("sync/mailbox_sync.rs", "load"),
    ("sync/idle.rs", "load_account"),
    ("sync/idle.rs", "load_accounts"),
    // Snapshot of `(provider, config)` the refresh compares its own against.
    ("utils/oauth/refresh.rs", "current_row"),
    // Compares the stored ciphertext with the snapshot for equality and
    // returns a bool; the value never leaves the function.
    ("utils/oauth/refresh.rs", "rejection_on_record"),
    // Return a `StoredOAuthAccount` whose caller maps it through
    // `decrypt_oauth_account`.
    ("db/accounts.rs", "load_stored_oauth_account"),
    ("db/accounts.rs", "load_stored_oauth_account_in_transaction"),
    // Passes the sealed value to `connect`, which decrypts it.
    ("server_rules/remote/sync.rs", "execute"),
    // Repositories moved out of the commands (ADR 0003): the calling command
    // decrypts what they return.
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
    ("db/sources.rs", "list_active"),
    ("db/sources.rs", "find_active"),
];

/// The most `SEALED_READERS` there may be. Lower it with every entry removed.
const MAX_SEALED_READERS: usize = 24;

const DECRYPTING: &[&str] = &[
    "decrypt_account_config",
    "decrypt_oauth_account",
    "provider_for_account",
    "access_token_from_account_config",
    "refresh_account_config",
];

const ENCRYPTING: &[&str] = &[
    "encrypt_account_config",
    "encrypt_oauth_config",
    "SealedConfig",
];

fn normalized(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The character ranges of `span` that are not inside a function nested in it.
fn own_ranges(span: &FnSpan, spans: &[FnSpan]) -> Vec<(usize, usize)> {
    let mut nested: Vec<(usize, usize)> = spans
        .iter()
        .filter(|other| other.start > span.start && other.end <= span.end)
        .map(|other| (other.start, other.end))
        .collect();
    nested.sort();
    let mut ranges = Vec::new();
    let mut at = span.start;
    for (start, end) in nested {
        if start >= at {
            ranges.push((at, start));
            at = end;
        }
    }
    ranges.push((at, span.end));
    ranges
}

/// The SQL statements a function runs: each of its string literals with `{NAME}`
/// placeholders filled from consts, each const SQL string it names, and every
/// such const joined with each literal (`format!("{COLUMNS} FROM accounts")`).
fn statements(
    code: &[char],
    span: &FnSpan,
    spans: &[FnSpan],
    consts: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut literals = Vec::new();
    let mut used = Vec::new();
    for (from, to) in own_ranges(span, spans) {
        let mut text: Vec<char> = code[from..to].to_vec();
        literals.extend(string_literals(&text, 0, text.len()));
        let blank: String = blank_literals(&text.drain(..).collect::<String>());
        for word in tokens(&blank) {
            if consts.contains_key(word) && !used.contains(&word.to_string()) {
                used.push(word.to_string());
            }
        }
    }
    let literals: Vec<String> = literals
        .into_iter()
        .map(|literal| {
            consts.iter().fold(literal, |text, (name, value)| {
                text.replace(&format!("{{{name}}}"), value)
            })
        })
        .collect();
    let mut statements: Vec<String> = literals.clone();
    // Only SQL-looking consts join the literals: `"encrypted-in-config"` is not
    // a column list.
    let is_sql = |value: &str| {
        let lower = normalized(value);
        tokens(&lower).iter().any(|word| {
            matches!(
                *word,
                "select" | "from" | "join" | "where" | "insert" | "update" | "set" | "returning"
            )
        })
    };
    for name in used.iter().filter(|name| is_sql(&consts[*name])) {
        let value = &consts[name];
        statements.push(value.clone());
        statements.extend(literals.iter().map(|literal| format!("{value} {literal}")));
    }
    statements.into_iter().map(|s| normalized(&s)).collect()
}

fn reads_config(statement: &str) -> bool {
    let words = tokens(statement);
    if matches!(
        words.first(),
        Some(&"insert" | &"update" | &"delete" | &"replace")
    ) {
        return false;
    }
    words.contains(&"config")
        && words
            .windows(2)
            .any(|pair| matches!(pair[0], "from" | "join") && pair[1] == "accounts")
}

fn writes_config(statement: &str) -> bool {
    let words = tokens(statement);
    words.iter().enumerate().any(|(at, word)| {
        if *word != "accounts" {
            return false;
        }
        let before = &words[at.saturating_sub(4)..at];
        let (stops, region): (&[&str], &[&str]) = if before.last() == Some(&"into") {
            (&["values", "select"], &words[at + 1..])
        } else if before.contains(&"update") {
            (&["where"], &words[at + 1..])
        } else {
            return false;
        };
        region
            .iter()
            .take_while(|word| !stops.contains(word))
            .any(|word| *word == "config")
    })
}

/// Functions in `source` that break the rule, as `name: reason`.
/// `sealed_reader` says whether a function may hand the column on sealed.
fn offenders(source: &str, sealed_reader: &dyn Fn(&str) -> bool) -> Vec<String> {
    let code: Vec<char> = production_code(source).chars().collect();
    let consts = string_consts(&code);
    let spans = function_spans(&code);
    let text = |from: usize, to: usize| code[from..to].iter().collect::<String>();
    let mut found = Vec::new();
    for span in &spans {
        let statements = statements(&code, span, &spans, &consts);
        let body = text(span.start, span.end);
        if statements.iter().any(|s| reads_config(s))
            && !DECRYPTING.iter().any(|name| body.contains(name))
            && !sealed_reader(&span.name)
        {
            found.push(format!(
                "{}: reads accounts.config without decrypting it",
                span.name
            ));
        }
        if statements.iter().any(|s| writes_config(s)) {
            let signature = text(span.start, span.body_start);
            let sealed = signature.contains("SealedConfig")
                || ENCRYPTING.iter().any(|name| body.contains(name));
            if !sealed {
                found.push(format!(
                    "{}: writes accounts.config without a SealedConfig or encrypt_account_config",
                    span.name
                ));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Names of the functions in `source` that read the column.
fn readers(source: &str) -> Vec<String> {
    let code: Vec<char> = production_code(source).chars().collect();
    let consts = string_consts(&code);
    let spans = function_spans(&code);
    spans
        .iter()
        .filter(|span| {
            statements(&code, span, &spans, &consts)
                .iter()
                .any(|s| reads_config(s))
        })
        .map(|span| span.name.clone())
        .collect()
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
        let source = std::fs::read_to_string(path).unwrap();
        assert!(
            readers(&source).iter().any(|reader| reader == name),
            "{file}::{name} no longer reads accounts.config: drop it from SEALED_READERS"
        );
    }
}

#[test]
fn the_exemption_list_stays_small() {
    // Every exemption is a place where credentials could leak back into
    // plaintext. Keep it deliberate.
    let exempt = source_files().iter().filter(|p| is_exempt(p)).count();
    // accounts.rs + db/mod.rs + credentials_reset.rs + commands/accounts.rs
    assert!(
        exempt <= 4,
        "credential accessor exemption list has grown to {exempt} files"
    );
    assert!(
        SEALED_READERS.len() <= MAX_SEALED_READERS,
        "SEALED_READERS has grown to {}: a function that returns the \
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
fn statements_broken_over_lines_do_not_slip_through() {
    let update = "
pub async fn set_config(conn: &mut SqliteConnection, config: &str) {
    sqlx::query(\"UPDATE
         accounts
         SET
           config = ?\").bind(config).execute(conn).await;
}
";
    assert_eq!(offenders(update, &nobody).len(), 1);
    let insert = "
pub async fn add(conn: &mut SqliteConnection, config: &str) {
    sqlx::query(\"INSERT\n  INTO\n accounts (id,\n config) VALUES (?, ?)\").bind(config).execute(conn).await;
}
";
    assert_eq!(offenders(insert, &nobody).len(), 1);
    let unrelated = "
pub async fn touch(conn: &mut SqliteConnection) {
    sqlx::query(\"UPDATE accounts SET updated_at = ? WHERE config IS NOT NULL\").execute(conn).await;
}
";
    assert!(offenders(unrelated, &nobody).is_empty());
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
fn a_const_select_with_a_nested_subquery_is_still_a_read() {
    let source = r#"
const SOURCE_SELECT: &str =
    "SELECT a.id, (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id) AS unread, a.config
     FROM accounts a";

pub async fn list_active(pool: &SqlitePool) -> Vec<Row> {
    sqlx::query_as(&format!("{SOURCE_SELECT} WHERE a.is_active = 1")).fetch_all(pool).await.unwrap()
}

pub async fn find_active(pool: &SqlitePool, id: &str) -> Option<Row> {
    sqlx::query_as(&format!("{SOURCE_SELECT} WHERE a.id = ?")).bind(id).fetch_optional(pool).await.unwrap()
}

pub async fn unrelated(pool: &SqlitePool) {
    sqlx::query("SELECT 1").execute(pool).await.unwrap();
}
"#;
    assert_eq!(
        offenders(source, &nobody),
        [
            "find_active: reads accounts.config without decrypting it",
            "list_active: reads accounts.config without decrypting it",
        ]
    );
    let inline = r#"
pub async fn list_active(pool: &SqlitePool) -> Vec<Row> {
    sqlx::query_as("SELECT a.id, (SELECT 1 FROM x) AS n, a.config FROM accounts a").fetch_all(pool).await.unwrap()
}
"#;
    assert_eq!(offenders(inline, &nobody).len(), 1);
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
fn a_test_looking_file_is_skipped_only_where_its_parent_declares_it() {
    let dir = std::env::temp_dir().join(format!("satchel-guard-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("mod.rs"),
        "#[cfg(test)]\nmod fixture_tests;\n// #[cfg(test)]\nmod commented_tests;\nmod live_tests;\n#[cfg(test)]\nmod tests;\n",
    )
    .unwrap();
    for name in [
        "fixture_tests.rs",
        "commented_tests.rs",
        "live_tests.rs",
        "tests.rs",
        "stray_tests.rs",
    ] {
        std::fs::write(dir.join(name), "").unwrap();
    }
    assert!(is_test_only(&dir.join("fixture_tests.rs")));
    assert!(is_test_only(&dir.join("tests.rs")));
    assert!(
        !is_test_only(&dir.join("live_tests.rs")),
        "declared without cfg(test)"
    );
    assert!(
        !is_test_only(&dir.join("commented_tests.rs")),
        "the attribute is a comment"
    );
    assert!(
        !is_test_only(&dir.join("stray_tests.rs")),
        "not declared at all"
    );
    std::fs::remove_dir_all(&dir).ok();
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
