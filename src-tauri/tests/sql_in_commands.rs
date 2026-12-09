//! Source scan: Tauri commands hold no SQL (ADR 0003, backlog P1-023).
//!
//! Persistence belongs in `satchel-core` repositories (`crates/satchel-core/src/db`);
//! a command validates, calls them and shapes the reply. The commands that still
//! hold `sqlx::query*` calls are listed below with their count. The list may only
//! shrink: a new call in a listed file, or in any other file, fails the scan, and
//! so does a count that is higher than it needs to be (lower the number, or drop
//! the entry once the file is clean). Test-only items do not count; code after
//! a test module does. Tokens count, not text: a string literal that mentions
//! `sqlx::query` does not, while `use sqlx::{query_scalar}` with a bare
//! `query_scalar(`, a renamed `QueryBuilder` or `sqlx` do. A file named
//! `tests.rs` or `*_tests.rs` is skipped only where its parent declares it
//! under `cfg(test)`.
//!
//! Shape mirrors `src/architecture/designSystem.test.ts`: exact match, no stale
//! entry, and a total budget that only falls.

mod common;

use common::{declared_test_only, sql_call_sites};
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
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if (name == "tests.rs" || name.ends_with("_tests.rs")) && declared_test_only(path) {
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

#[test]
fn a_string_literal_that_mentions_sqlx_is_not_a_call() {
    let source = r##"
fn f() {
    let doc = "use sqlx::query for this";
    let raw = r#"sqlx::query_as(QueryBuilder::new())"#;
    log("sqlx::raw_sql");
}
"##;
    assert_eq!(sql_call_sites(source), 0);
    let real = r#"fn f() { sqlx::query("SELECT 'sqlx::query'"); }"#;
    assert_eq!(sql_call_sites(real), 1);
}

#[test]
fn a_renamed_query_builder_still_counts() {
    let aliased = "use sqlx::QueryBuilder as Qb;\nfn f() { let _ = Qb::new(\"SELECT 1\"); }";
    assert_eq!(sql_call_sites(aliased), 1);
    let grouped = "use sqlx::{Row, QueryBuilder as Builder, Sqlite};\nfn f() { Builder::<Sqlite>::new(\"x\"); }";
    assert_eq!(sql_call_sites(grouped), 1);
    let type_alias =
        "type Rows = sqlx::QueryBuilder<'static, sqlx::Sqlite>;\nfn f() { Rows::new(\"x\"); }";
    assert_eq!(sql_call_sites(type_alias), 1);
    let qualified = "fn f() { let _ = sqlx::QueryBuilder::<sqlx::Sqlite>::new(\"x\"); }";
    assert_eq!(sql_call_sites(qualified), 1);
    let other = "fn f() { MyQueryBuilder::new(); other::QueryBuilder::new(); }";
    assert_eq!(sql_call_sites(other), 0, "someone else's builder");
}

#[test]
fn a_renamed_sqlx_crate_still_counts() {
    let whole = "use sqlx as db;\nfn f() { db::query(\"x\"); db::query_scalar::<_, i64>(\"y\"); }";
    assert_eq!(sql_call_sites(whole), 2);
    let own = "use sqlx::{self as store, Row};\nfn f() { store::raw_sql(\"x\"); let _ = store::QueryBuilder::<store::Sqlite>::new(\"y\"); }";
    assert_eq!(sql_call_sites(own), 2);
    let extern_crate =
        "extern crate sqlx as backing;\nfn f() { backing::query_as::<_, (i64,)>(\"x\"); }";
    assert_eq!(sql_call_sites(extern_crate), 1);
    let unrelated = "use diesel as db;\nfn f() { db::query(\"x\"); }";
    assert_eq!(sql_call_sites(unrelated), 0);
}

#[test]
fn a_test_looking_file_is_skipped_only_where_its_parent_declares_it() {
    let dir = std::env::temp_dir().join(format!("satchel-sql-scan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("mod.rs"),
        "#[cfg(test)]\nmod declared_tests;\nmod live_tests;\n#[cfg(test)]\n#[path = \"moved_tests.rs\"]\nmod moved;\n",
    )
    .unwrap();
    for name in [
        "declared_tests.rs",
        "live_tests.rs",
        "moved_tests.rs",
        "stray_tests.rs",
    ] {
        std::fs::write(dir.join(name), "fn f() { sqlx::query(\"x\"); }").unwrap();
    }
    assert_eq!(production_calls(&dir.join("declared_tests.rs")), None);
    assert_eq!(production_calls(&dir.join("moved_tests.rs")), None);
    assert_eq!(production_calls(&dir.join("live_tests.rs")), Some(1));
    assert_eq!(production_calls(&dir.join("stray_tests.rs")), Some(1));
    std::fs::remove_dir_all(&dir).ok();
}
