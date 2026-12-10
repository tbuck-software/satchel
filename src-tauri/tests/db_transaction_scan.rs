//! Source scan: a transaction that writes has to start with `BEGIN IMMEDIATE`.
//!
//! In WAL mode SQLite refuses to upgrade a reader snapshot to a writer once
//! another connection committed in between, and it answers that with
//! `SQLITE_BUSY_SNAPSHOT` — for which it never calls the busy handler, so the
//! pool's `busy_timeout` does not cover it. Taking the write lock up front is
//! the only thing that does.
//!
//! A deferred transaction writes if its body holds a write statement, or hands
//! its binding to a function that writes. Which functions write is read from
//! both crates: those taking a connection, transaction or executor that hold a
//! write statement, and those that pass one on to such a function. Calls are
//! matched by name. A transaction wrapped in a type of its own is not followed.
//!
//! `.begin()` on a transaction is a savepoint; its writes count for the outer
//! one. A `&mut SqliteConnection` parameter proves no transaction, so a savepoint
//! on it has to be listed in `IN_CALLER_TRANSACTION`.

mod common;

use common::{
    blank_literals, declared_test_only, enclosing_fn, function_spans, production_code, tokens,
    FnSpan,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Statements that make a transaction a writer. `.execute(` catches the
/// query-builder calls whose SQL never appears as a literal.
const WRITE_MARKERS: &[&str] = &[
    ".execute(",
    "INSERT ",
    "UPDATE ",
    "DELETE ",
    "REPLACE INTO",
    "CREATE ",
    "DROP ",
];

/// Deferred transactions that write only to the `temp` database, which needs no
/// write lock on the main one. One of them runs on a read-only database.
const TEMP_ONLY: &[(&str, &str)] = &[
    ("db/search_index.rs", "backup_search_index_intact"),
    ("db/search_index.rs", "cc_matches"),
];

/// Savepoints on a bare connection whose callers hold `BEGIN IMMEDIATE`: this
/// one is a data repair block, run only by `data_repairs::run`.
const IN_CALLER_TRANSACTION: &[(&str, &str)] = &[("db/sent_copies.rs", "sent_local_copies_block")];

fn app_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn core_src() -> PathBuf {
    app_dir()
        .parent()
        .expect("src-tauri has a parent")
        .join("crates/satchel-core/src")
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

/// The production code of every file below `roots`.
fn sources(roots: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    for root in roots {
        rust_files(root, &mut files);
    }
    files
        .into_iter()
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str());
            let test_named =
                name.is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"));
            !(test_named && declared_test_only(path))
        })
        .map(|path| {
            let source = std::fs::read_to_string(&path).expect("read scanned file");
            (path, production_code(&source))
        })
        .collect()
}

/// A file as characters, with and without its string literals.
struct Code {
    text: Vec<char>,
    blank: Vec<char>,
    spans: Vec<FnSpan>,
}

impl Code {
    fn new(source: &str) -> Self {
        let text: Vec<char> = source.chars().collect();
        let blank = blank_literals(source).chars().collect();
        let spans = function_spans(&text);
        Self { text, blank, spans }
    }

    fn written(&self, from: usize, to: usize) -> bool {
        let body: String = self.text[from..to].iter().collect();
        WRITE_MARKERS.iter().any(|marker| body.contains(marker))
    }
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Every `name(args)` in blanked code, a turbofish skipped.
fn calls(code: &[char]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (open, _) in code.iter().enumerate().filter(|(_, c)| **c == '(') {
        let mut end = open;
        if end > 0 && code[end - 1] == '>' {
            let mut depth = 0i32;
            while end > 0 {
                end -= 1;
                match code[end] {
                    '>' => depth += 1,
                    '<' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
            }
            end = end.saturating_sub(2);
        }
        let mut start = end;
        while start > 0 && is_ident(code[start - 1]) {
            start -= 1;
        }
        if start == end {
            continue;
        }
        let mut depth = 0i32;
        let close = (open..code.len()).find(|&at| {
            match code[at] {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        found.push((
            code[start..end].iter().collect(),
            code[open + 1..close.unwrap_or(code.len())].iter().collect(),
        ));
    }
    found
}

/// Names of the functions that write through a connection they are handed.
fn writing_functions(files: &[Code]) -> BTreeSet<String> {
    let takes_connection = |code: &Code, span: &FnSpan| {
        let signature: String = code.blank[span.start..span.body_start].iter().collect();
        ["SqliteConnection", "Transaction<", "Executor"]
            .iter()
            .any(|handle| signature.contains(handle))
    };
    let mut writers = BTreeSet::new();
    let mut forwarding = Vec::new();
    for code in files {
        for span in code
            .spans
            .iter()
            .filter(|span| takes_connection(code, span))
        {
            if code.written(span.body_start, span.end) {
                writers.insert(span.name.clone());
            } else {
                let called: Vec<String> = calls(&code.blank[span.body_start..span.end])
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect();
                forwarding.push((span.name.clone(), called));
            }
        }
    }
    loop {
        let found: Vec<String> = forwarding
            .iter()
            .filter(|(name, called)| {
                !writers.contains(name) && called.iter().any(|call| writers.contains(call))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if found.is_empty() {
            return writers;
        }
        writers.extend(found);
    }
}

/// Where each `.begin()` in the blanked code starts.
fn openings(code: &[char]) -> Vec<usize> {
    let opening: Vec<char> = ".begin()".chars().collect();
    (0..code.len())
        .filter(|&at| code[at..].starts_with(&opening))
        .collect()
}

/// The identifier `.begin()` at `at` is called on; empty after a call.
fn receiver(code: &[char], at: usize) -> String {
    let mut end = at;
    while end > 0 && code[end - 1].is_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && is_ident(code[start - 1]) {
        start -= 1;
    }
    code[start..end].iter().collect()
}

/// The name the `let` statement holding `at` binds.
fn binding(code: &Code, span: &FnSpan, at: usize) -> String {
    let before: String = code.blank[span.body_start..at].iter().collect();
    before
        .rsplit_once("let ")
        .and_then(|(_, rest)| tokens(rest).into_iter().find(|word| *word != "mut"))
        .unwrap_or("tx")
        .to_string()
}

/// Whether `name` already is a transaction at `at`: a parameter of that type,
/// or bound by an earlier `begin…` call.
fn is_open_handle(code: &Code, span: &FnSpan, at: usize, name: &str) -> bool {
    let signature: String = code.blank[span.start..span.body_start].iter().collect();
    let parameter = signature.split(['(', ',']).any(|part| {
        let part = part.trim_start();
        let part = part.strip_prefix("mut ").unwrap_or(part);
        part.strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
            && part.contains("Transaction")
    });
    let before: String = code.blank[span.body_start..at].iter().collect();
    let local = before.split("let ").skip(1).any(|statement| {
        let statement = statement.split(';').next().unwrap_or_default();
        let mut words = tokens(statement).into_iter().filter(|word| *word != "mut");
        words.next() == Some(name) && words.any(|word| word.starts_with("begin"))
    });
    parameter || local
}

/// Where the block holding `at` closes.
fn block_end(code: &[char], at: usize, limit: usize) -> usize {
    let mut depth = 0usize;
    for (index, character) in code.iter().enumerate().take(limit).skip(at) {
        match character {
            '{' => depth += 1,
            '}' if depth == 0 => return index,
            '}' => depth -= 1,
            _ => {}
        }
    }
    limit
}

/// The functions that open a deferred transaction which writes.
fn deferred_writers(code: &Code, writers: &BTreeSet<String>) -> Vec<String> {
    let commit = ".commit()";
    let openings = openings(&code.blank);
    let mut found = Vec::new();
    for &at in &openings {
        let Some(span) = enclosing_fn(&code.spans, at) else {
            continue;
        };
        if is_open_handle(code, span, at, &receiver(&code.blank, at)) {
            continue;
        }
        let mut bindings = vec![binding(code, span, at)];
        let block = block_end(&code.blank, at, span.end);
        let rest: String = code.blank[at..block].iter().collect();
        // The commit of the transaction itself, not of a savepoint in it.
        let end = rest
            .find(&format!("{}{commit}", bindings[0]))
            .map_or(block, |bytes| {
                at + rest[..bytes].chars().count() + bindings[0].len() + commit.len()
            });
        for &later in openings.iter().filter(|&&later| later > at && later < end) {
            if bindings.contains(&receiver(&code.blank, later)) {
                bindings.push(binding(code, span, later));
            }
        }
        let passed_on = calls(&code.blank[at..end]).iter().any(|(name, args)| {
            writers.contains(name)
                && tokens(args)
                    .iter()
                    .any(|word| bindings.iter().any(|binding| binding == word))
        });
        if passed_on || code.written(at, end) {
            found.push(span.name.clone());
        }
    }
    found
}

#[test]
fn read_then_write_transactions_use_begin_immediate() {
    let all: Vec<Code> = sources(&[app_dir().join("src"), core_src()])
        .iter()
        .map(|(_, source)| Code::new(source))
        .collect();
    let writers = writing_functions(&all);
    let scanned = sources(&[
        app_dir().join("src/sync"),
        app_dir().join("src/commands"),
        core_src().join("db"),
    ]);
    assert!(
        scanned.len() > 20,
        "transaction scan found only {} files — the roots moved",
        scanned.len()
    );

    let mut offenders = Vec::new();
    let mut exempted = BTreeSet::new();
    for (path, source) in &scanned {
        let file = path.to_string_lossy().replace('\\', "/");
        for function in deferred_writers(&Code::new(source), &writers) {
            match TEMP_ONLY
                .iter()
                .chain(IN_CALLER_TRANSACTION)
                .find(|(suffix, name)| file.ends_with(suffix) && *name == function)
            {
                Some(entry) => {
                    exempted.insert(*entry);
                }
                None => offenders.push(format!("{file}: {function}")),
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "these transactions write and must use `begin_with(\"BEGIN IMMEDIATE\")`:\n  {}",
        offenders.join("\n  ")
    );
    assert_eq!(
        exempted.len(),
        TEMP_ONLY.len() + IN_CALLER_TRANSACTION.len(),
        "an exemption no longer matches: drop it"
    );
}

#[test]
fn writes_behind_repository_calls_are_seen() {
    let repository = r#"
async fn insert(conn: &mut SqliteConnection) { sqlx::query("INSERT INTO t VALUES (1)").execute(conn).await; }
async fn forwards(tx: &mut Transaction<'_, Sqlite>) { insert(&mut *tx).await; }
async fn count<'e, E: Executor<'e>>(executor: E) { sqlx::query("SELECT 1").fetch_one(executor).await; }
"#;
    let callers = r#"
async fn direct(pool: &SqlitePool) { let mut tx = pool.begin().await; insert(&mut tx).await; tx.commit().await; }
async fn transitive(pool: &SqlitePool) {
    let mut write = pool
        .begin()
        .await;
    store::forwards(&mut write).await;
    write.commit().await;
}
async fn immediate(pool: &SqlitePool) { let mut tx = pool.begin_with("BEGIN IMMEDIATE").await; insert(&mut tx).await; }
async fn reads(pool: &SqlitePool) { let mut tx = pool.begin().await; count(&mut *tx).await; tx.commit().await; }
async fn after_commit(pool: &SqlitePool) { let mut tx = pool.begin().await; tx.commit().await; insert(&mut tx).await; }
async fn through_a_savepoint(pool: &SqlitePool) {
    let mut tx = pool.begin().await;
    let mut savepoint = tx.begin().await;
    savepoint.commit().await;
    let mut second = tx.begin().await;
    insert(&mut second).await;
    tx.commit().await;
}
async fn on_a_bare_connection(connection: &mut SqliteConnection) { let mut inner = connection.begin().await; insert(&mut inner).await; }
async fn in_a_passed_transaction(outer: &mut Transaction<'_, Sqlite>) { let mut inner = outer.begin().await; insert(&mut inner).await; }
async fn savepoint_of_a_write(pool: &SqlitePool) {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await;
    let mut inner = tx.begin().await;
    insert(&mut inner).await;
}
async fn read_in_its_own_block(pool: &SqlitePool) {
    if cached {
        let mut tx = pool.begin().await;
        read(&mut tx).await;
        return;
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await;
    insert(&mut tx).await;
    tx.commit().await;
}
async fn own_connection(pool: &SqlitePool) {
    let mut conn = pool.acquire().await;
    let mut tx = conn.begin().await;
    insert(&mut tx).await;
}
"#;
    let writers = writing_functions(&[Code::new(repository)]);
    assert_eq!(
        writers.iter().collect::<Vec<_>>(),
        ["forwards", "insert"],
        "only what writes"
    );
    assert_eq!(
        deferred_writers(&Code::new(callers), &writers),
        [
            "direct",
            "transitive",
            "through_a_savepoint",
            "on_a_bare_connection",
            "own_connection"
        ]
    );
}
