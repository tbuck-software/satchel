//! Source scan: Tauri commands hold no SQL (ADR 0003, backlog P1-023).
//!
//! Persistence belongs in `satchel-core` repositories (`crates/satchel-core/src/db`);
//! a command validates, calls them and shapes the reply. The commands that still
//! hold `sqlx::query*` calls are listed below with their count. The list may only
//! shrink: a new call in a listed file, or in any other file, fails the scan, and
//! so does a count that is higher than it needs to be (lower the number, or drop
//! the entry once the file is clean). Test-only items do not count; code after
//! a test module does. Imported forms count too: `use sqlx::{query_scalar}` and
//! a bare `query_scalar(`.
//!
//! Shape mirrors `src/architecture/designSystem.test.ts`: exact match, no stale
//! entry, and a total budget that only falls.

mod common;

use common::sql_call_sites;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// `sqlx::query*` calls outside test modules, per command file (path relative
/// to `src/commands`).
const KNOWN: &[(&str, usize)] = &[("backup.rs", 20)];

/// The most `sqlx::query*` calls the commands may hold in total. Lower it with
/// every file that shrinks; never raise it.
const BUDGET: usize = 20;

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

/// Calls in a file's production code; `None` for a file that is all tests.
fn production_calls(path: &Path) -> Option<usize> {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_tests.rs"))
    {
        return None;
    }
    let source = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {path:?}: {err}"));
    Some(sql_call_sites(&source))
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
        let Some(count) = production_calls(&path) else {
            continue;
        };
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

#[test]
fn code_after_a_test_module_still_counts() {
    let source = r#"
fn before() { sqlx::query("SELECT 1"); }
#[cfg(test)]
mod tests {
    fn fixture() { let _ = "}"; sqlx::query("SELECT 2"); }
}
fn after() { sqlx::query_scalar::<_, i64>("SELECT 3"); }
"#;
    assert_eq!(sql_call_sites(source), 2);
}

#[test]
fn test_gated_items_of_any_kind_are_skipped_alone() {
    let source = r#"
#[cfg(test)]
use sqlx::{query, Row};
#[cfg(all(test, desktop))]
mod desktop_tests { fn t() { sqlx::query("SELECT 1"); } }
#[cfg(test)]
fn helper() { sqlx::query("SELECT 2"); }
fn live() { sqlx::query("SELECT 3"); }
"#;
    assert_eq!(sql_call_sites(source), 1);
}

#[test]
fn imported_and_macro_forms_count() {
    let grouped =
        "use sqlx::{query_scalar, Row};\nfn f() { query_scalar::<_, i64>(\"SELECT 1\"); }";
    assert_eq!(sql_call_sites(grouped), 1);
    let aliased = "use sqlx::query as q;\nfn f() { q(\"SELECT 1\"); }\nfn g() { query(\"x\"); }";
    assert_eq!(sql_call_sites(aliased), 1, "only the alias is sqlx");
    let glob = "use sqlx::*;\nfn f() { query_as::<_, (i64,)>(\"SELECT 1\"); }";
    assert_eq!(sql_call_sites(glob), 1);
    let macros = "fn f() { sqlx::query!(\"SELECT 1\"); sqlx::query_as!(R, \"SELECT 2\"); sqlx::query_scalar!(\"SELECT 3\"); }";
    assert_eq!(sql_call_sites(macros), 3);
    let builder = "use sqlx::QueryBuilder;\nfn f() { let _ = QueryBuilder::<sqlx::Sqlite>::new(\"SELECT 1\"); }";
    assert_eq!(sql_call_sites(builder), 1);
}

#[test]
fn names_that_are_not_sqlx_do_not_count() {
    let source = r#"
use crate::store::query;
// sqlx::query in a comment
fn f() { query("x"); let s = "see docs"; self.query(1); store::query(2); }
"#;
    assert_eq!(sql_call_sites(source), 0);
}
