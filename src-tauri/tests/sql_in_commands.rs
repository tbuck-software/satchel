//! Source scan: Tauri commands hold no SQL (ADR 0003, backlog P1-023).
//!
//! Persistence belongs in `satchel-core` repositories (`crates/satchel-core/src/db`);
//! a command validates, calls them and shapes the reply. The commands that still
//! hold `sqlx::query*` calls are listed below with their count. The list may only
//! shrink: a new call in a listed file, or in any other file, fails the scan, and
//! so does a count that is higher than it needs to be (lower the number, or drop
//! the entry once the file is clean). Test modules do not count.
//!
//! Shape mirrors `src/architecture/designSystem.test.ts`: exact match, no stale
//! entry, and a total budget that only falls.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `sqlx::query*` calls outside test modules, per command file (path relative
/// to `src/commands`).
const KNOWN: &[(&str, usize)] = &[
    ("accounts.rs", 1),
    ("app_update.rs", 5),
    ("attachments.rs", 6),
    ("backup.rs", 20),
    ("diagnostics.rs", 9),
    ("groupware.rs", 2),
    ("inline_cache.rs", 3),
    ("message_body.rs", 2),
    ("messages.rs", 7),
    ("messages/eml_attachments.rs", 1),
    ("move_threads.rs", 1),
    ("notification_navigation.rs", 3),
    ("notification_reply.rs", 17),
    ("notifications.rs", 16),
    ("onboarding.rs", 1),
    ("outbox.rs", 3),
    ("pgp.rs", 26),
    ("plugins.rs", 2),
    ("provider_features.rs", 6),
    ("relay_push/desktop.rs", 10),
    ("rules.rs", 31),
    ("server_rules.rs", 6),
    ("server_search.rs", 4),
    ("smime.rs", 1),
    ("sources.rs", 23),
    ("tasks.rs", 2),
    ("threads.rs", 11),
    ("tls_exceptions.rs", 2),
    ("tray.rs", 8),
    ("tray_mobile.rs", 1),
    ("ui_strings.rs", 2),
];

/// The most `sqlx::query*` calls the commands may hold in total. Lower it with
/// every file that shrinks; never raise it.
const BUDGET: usize = 232;

const MARKERS: &[&str] = &["sqlx::query", "sqlx::QueryBuilder"];

fn commands_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/commands")
}

fn rust_files(root: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(root).unwrap_or_else(|err| panic!("read {root:?}: {err}"));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Production code of a file: everything before the top-level
/// `#[cfg(test)] mod …`. Files named `*_tests.rs` hold nothing else.
fn production_source(path: &Path) -> Option<String> {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_tests.rs"))
    {
        return None;
    }
    let source =
        std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
    let mut kept = String::new();
    let mut previous = "";
    for line in source.lines() {
        let opens_tests = previous == "#[cfg(test)]"
            && (line.starts_with("mod ") || line.starts_with("pub mod "));
        if opens_tests {
            break;
        }
        kept.push_str(line);
        kept.push('\n');
        previous = line;
    }
    Some(kept)
}

fn counted() -> BTreeMap<String, usize> {
    let root = commands_root();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(
        files.len() > 30,
        "SQL scan found only {} files: the root moved",
        files.len()
    );
    let mut counts = BTreeMap::new();
    for path in files {
        let Some(source) = production_source(&path) else {
            continue;
        };
        let count: usize = MARKERS
            .iter()
            .map(|marker| source.matches(marker).count())
            .sum();
        if count > 0 {
            let relative = path
                .strip_prefix(&root)
                .expect("under commands")
                .to_string_lossy()
                .replace('\\', "/");
            counts.insert(relative, count);
        }
    }
    counts
}

#[test]
fn commands_hold_no_new_sql() {
    let known: BTreeMap<&str, usize> = KNOWN.iter().copied().collect();
    let mut problems = Vec::new();
    for (file, count) in counted() {
        match known.get(file.as_str()) {
            None => problems.push(format!(
                "{file}: {count} sqlx::query call(s) in a command file. Move them into a \
                 satchel-core repository (crates/satchel-core/src/db)."
            )),
            Some(&allowed) if count > allowed => problems.push(format!(
                "{file}: {count} sqlx::query calls, budget {allowed}. Put the new query in a \
                 satchel-core repository instead."
            )),
            Some(&allowed) if count < allowed => problems.push(format!(
                "{file}: down to {count} (budget {allowed}). Lower the entry in KNOWN, and BUDGET \
                 with it."
            )),
            Some(_) => {}
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn known_list_has_no_stale_entries() {
    let counts = counted();
    let stale: Vec<&str> = KNOWN
        .iter()
        .map(|(file, _)| *file)
        .filter(|file| !counts.contains_key(*file))
        .collect();
    assert!(
        stale.is_empty(),
        "no sqlx::query left in {stale:?}: drop the entry from KNOWN"
    );
}

#[test]
fn total_budget_only_shrinks() {
    let known_total: usize = KNOWN.iter().map(|(_, count)| count).sum();
    assert_eq!(
        known_total, BUDGET,
        "BUDGET must equal the sum of KNOWN ({known_total})"
    );
    let total: usize = counted().values().sum();
    assert_eq!(total, BUDGET, "commands hold {total} sqlx::query calls");
}
