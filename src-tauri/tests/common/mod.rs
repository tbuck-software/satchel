//! Lexing shared by the source scans: comments and test-only items out,
//! string literals left alone.
#![allow(dead_code)]

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Exclusive end of the string or char literal starting at `i`, if one does.
fn literal_end(c: &[char], i: usize) -> Option<usize> {
    let len = c.len();
    let after_ident = i > 0 && is_ident(c[i - 1]);
    let mut j = i;
    if !after_ident && (c[j] == 'r' || (c[j] == 'b' && c.get(j + 1) == Some(&'r'))) {
        let mut k = if c[j] == 'b' { j + 2 } else { j + 1 };
        let mut hashes = 0;
        while c.get(k) == Some(&'#') {
            hashes += 1;
            k += 1;
        }
        if c.get(k) == Some(&'"') {
            k += 1;
            while k < len {
                if c[k] == '"' && (0..hashes).all(|h| c.get(k + 1 + h) == Some(&'#')) {
                    return Some(k + 1 + hashes);
                }
                k += 1;
            }
            return Some(len);
        }
    }
    if !after_ident && c[j] == 'b' && matches!(c.get(j + 1), Some('"') | Some('\'')) {
        j += 1;
    }
    match c[j] {
        '"' => {
            let mut k = j + 1;
            while k < len {
                match c[k] {
                    '\\' => k += 2,
                    '"' => return Some(k + 1),
                    _ => k += 1,
                }
            }
            Some(len)
        }
        '\'' => {
            if c.get(j + 1) == Some(&'\\') {
                let mut k = j + 3;
                while k < len && c[k] != '\'' {
                    k += 1;
                }
                Some((k + 1).min(len))
            } else if c.get(j + 2) == Some(&'\'') {
                Some(j + 3)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn starts_with(c: &[char], i: usize, text: &str) -> bool {
    text.chars()
        .enumerate()
        .all(|(n, ch)| c.get(i + n) == Some(&ch))
}

/// The source without `//` and `/* */` comments (line breaks stay).
pub fn strip_comments(source: &str) -> String {
    let c: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < c.len() {
        if let Some(end) = literal_end(&c, i) {
            out.extend(&c[i..end]);
            i = end;
        } else if starts_with(&c, i, "//") {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if starts_with(&c, i, "/*") {
            let mut depth = 0;
            while i < c.len() {
                if starts_with(&c, i, "/*") {
                    depth += 1;
                    i += 2;
                } else if starts_with(&c, i, "*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if c[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn skip_whitespace(c: &[char], mut i: usize) -> usize {
    while i < c.len() && c[i].is_whitespace() {
        i += 1;
    }
    i
}

/// End of the `#[...]` attribute starting at `i`.
fn skip_attribute(c: &[char], mut i: usize) -> usize {
    let mut depth = 0;
    while i < c.len() {
        if let Some(end) = literal_end(c, i) {
            i = end;
            continue;
        }
        match c[i] {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    c.len()
}

/// End of the item at `i`: its matching `}` (plus a trailing `;`), or its `;`.
fn skip_item(c: &[char], mut i: usize) -> usize {
    i = skip_whitespace(c, i);
    while starts_with(c, i, "#[") {
        i = skip_whitespace(c, skip_attribute(c, i));
    }
    let mut depth = 0usize;
    while i < c.len() {
        if let Some(end) = literal_end(c, i) {
            i = end;
            continue;
        }
        match c[i] {
            '{' => depth += 1,
            '}' if depth == 0 => return i,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let next = skip_whitespace(c, i + 1);
                    return if c.get(next) == Some(&';') {
                        next + 1
                    } else {
                        i + 1
                    };
                }
            }
            ';' if depth == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    c.len()
}

/// The source without items gated on `cfg(test)`; whatever follows such an
/// item stays.
pub fn strip_test_items(source: &str) -> String {
    let c: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < c.len() {
        if let Some(end) = literal_end(&c, i) {
            out.extend(&c[i..end]);
            i = end;
        } else if starts_with(&c, i, "#[cfg(test)]") || starts_with(&c, i, "#[cfg(all(test") {
            i = skip_item(&c, skip_attribute(&c, i));
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// What ships: no comments, no test-only items.
pub fn production_code(source: &str) -> String {
    strip_test_items(&strip_comments(source))
}

const SQLX_QUERY_NAMES: &[&str] = &[
    "query",
    "query_as",
    "query_scalar",
    "query_with",
    "query_as_with",
    "query_scalar_with",
    "query_unchecked",
    "query_as_unchecked",
    "query_scalar_unchecked",
    "raw_sql",
];

pub fn tokens(text: &str) -> Vec<&str> {
    text.split(|ch: char| !is_ident(ch))
        .filter(|t| !t.is_empty())
        .collect()
}

/// The code with every string and char literal emptied to spaces, so what is
/// left to match is code and nothing a literal merely says.
pub fn blank_literals(code: &str) -> String {
    let c: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    while i < c.len() {
        if let Some(end) = literal_end(&c, i) {
            out.push('"');
            for ch in &c[i + 1..end.saturating_sub(1).max(i + 1)] {
                out.push(if *ch == '\n' { '\n' } else { ' ' });
            }
            out.push('"');
            i = end;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// What the `use`, `extern crate` and `type` statements of sqlx bring in,
/// under the names they bring it in as.
#[derive(Default)]
struct SqlxNames {
    /// Names `sqlx` itself goes by (`use sqlx as db`).
    crates: Vec<String>,
    /// Functions and macros that run SQL, as called.
    calls: Vec<String>,
    /// `QueryBuilder` as named.
    builders: Vec<String>,
}

fn read_statement(words: &[&str], names: &mut SqlxNames) {
    if !words.contains(&"sqlx") {
        return;
    }
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        let alias = (words.get(index + 1) == Some(&"as"))
            .then(|| words.get(index + 2).copied())
            .flatten()
            .filter(|alias| *alias != "_");
        if word == "sqlx" || word == "self" {
            if let Some(alias) = alias {
                names.crates.push(alias.to_string());
            }
        } else if SQLX_QUERY_NAMES.contains(&word) {
            names.calls.push(alias.unwrap_or(word).to_string());
        } else if word == "QueryBuilder" {
            names.builders.push(alias.unwrap_or(word).to_string());
        }
        index += 1;
    }
}

/// Blank the statements that only import; collect the names they bring in.
fn split_imports(code: &str) -> (String, SqlxNames) {
    let c: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut names = SqlxNames::default();
    let mut i = 0;
    while i < c.len() {
        let word_start = i == 0 || !is_ident(c[i - 1]);
        let keyword = |kw: &str| {
            starts_with(&c, i, kw) && c.get(i + kw.len()).is_some_and(|ch| ch.is_whitespace())
        };
        if word_start && (keyword("use") || keyword("extern")) {
            let mut end = i;
            while end < c.len() && c[end] != ';' {
                end += 1;
            }
            let statement: String = c[i..end.min(c.len())].iter().collect();
            let words = tokens(&statement);
            read_statement(&words, &mut names);
            if statement.contains('*') && words.contains(&"sqlx") {
                names
                    .calls
                    .extend(SQLX_QUERY_NAMES.iter().map(|n| n.to_string()));
                names.builders.push("QueryBuilder".to_string());
            }
            out.push(' ');
            i = (end + 1).min(c.len());
        } else if word_start && keyword("type") {
            // `type Rows = sqlx::QueryBuilder<Sqlite>;` renames the builder.
            let mut end = i;
            while end < c.len() && c[end] != ';' {
                end += 1;
            }
            let statement: String = c[i..end.min(c.len())].iter().collect();
            let words = tokens(&statement);
            if words.contains(&"QueryBuilder") {
                if let Some(alias) = words.get(1) {
                    names.builders.push((*alias).to_string());
                }
            }
            out.push(c[i]);
            i += 1;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    (out, names)
}

/// Occurrences of `needle` not glued to the end of a longer identifier.
fn count_paths(code: &[char], needle: &str, qualified_ok: bool) -> usize {
    let n: Vec<char> = needle.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i + n.len() <= code.len() {
        if code[i..i + n.len()] == n[..] && (i == 0 || !is_ident(code[i - 1])) {
            let mut before = i;
            while before > 0 && code[before - 1].is_whitespace() {
                before -= 1;
            }
            let path_tail = before >= 2 && code[before - 2] == ':' && code[before - 1] == ':';
            if qualified_ok || !path_tail {
                count += 1;
            }
        }
        i += 1;
    }
    count
}

/// Calls of `name` as a bare function or macro: not a path tail, not a method.
fn bare_calls(code: &[char], name: &str) -> usize {
    let n: Vec<char> = name.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i + n.len() <= code.len() {
        if code[i..i + n.len()] == n[..] && (i == 0 || !is_ident(code[i - 1])) {
            let mut before = i;
            while before > 0 && code[before - 1].is_whitespace() {
                before -= 1;
            }
            let qualified = before > 0 && matches!(code[before - 1], ':' | '.');
            let after = skip_whitespace(code, i + n.len());
            let called =
                matches!(code.get(after), Some('(') | Some('!')) || starts_with(code, after, "::<");
            if !qualified && called && !code.get(i + n.len()).is_some_and(|ch| is_ident(*ch)) {
                count += 1;
            }
        }
        i += 1;
    }
    count
}

/// Places in `source` (a whole file) that run SQL through sqlx outside test
/// code: `sqlx::query*` paths and macros, `QueryBuilder::`, and the same
/// functions called by an imported name. Tokens only: a string literal that
/// mentions `sqlx::query` does not count, and renamed imports do.
pub fn sql_call_sites(source: &str) -> usize {
    let (code, names) = split_imports(&blank_literals(&production_code(source)));
    let code: Vec<char> = code.chars().collect();
    let mut crates = vec!["sqlx".to_string()];
    crates.extend(names.crates);
    crates.sort();
    crates.dedup();
    let mut builders = vec!["QueryBuilder".to_string()];
    builders.extend(names.builders);
    builders.sort();
    builders.dedup();
    let mut calls = names.calls;
    calls.sort();
    calls.dedup();

    let mut total = 0;
    for krate in &crates {
        total += count_paths(&code, &format!("{krate}::query"), true);
        total += count_paths(&code, &format!("{krate}::raw_sql"), true);
        total += count_paths(&code, &format!("{krate}::QueryBuilder::"), true);
    }
    for builder in &builders {
        total += count_paths(&code, &format!("{builder}::"), false);
    }
    for call in &calls {
        total += bare_calls(&code, call);
    }
    total
}

/// Contents of the string literals between `from` and `to`, escapes folded.
pub fn string_literals(code: &[char], from: usize, to: usize) -> Vec<String> {
    let mut found = Vec::new();
    let mut i = from;
    while i < to {
        let Some(end) = literal_end(code, i) else {
            i += 1;
            continue;
        };
        let mut open = i;
        if code[open] == 'b' {
            open += 1;
        }
        let raw = code.get(open) == Some(&'r');
        let mut hashes = 0;
        if raw {
            open += 1;
            while code.get(open) == Some(&'#') {
                hashes += 1;
                open += 1;
            }
        }
        if code.get(open) == Some(&'"') {
            let close = end.saturating_sub(1 + hashes).max(open + 1);
            let inner = &code[open + 1..close.min(end)];
            let mut text = String::new();
            let mut k = 0;
            while k < inner.len() {
                if !raw && inner[k] == '\\' {
                    match inner.get(k + 1) {
                        Some('\n') => {
                            k += 2;
                            while k < inner.len() && inner[k].is_whitespace() {
                                k += 1;
                            }
                            continue;
                        }
                        Some('n') | Some('t') | Some('r') => text.push(' '),
                        Some(other) => text.push(*other),
                        None => {}
                    }
                    k += 2;
                } else {
                    text.push(inner[k]);
                    k += 1;
                }
            }
            found.push(text);
        }
        i = end;
    }
    found
}

/// `const NAME: &str = "…";` items (and `static`), by name, with the literals
/// of their initialiser joined.
pub fn string_consts(code: &[char]) -> std::collections::BTreeMap<String, String> {
    let mut consts = std::collections::BTreeMap::new();
    let mut i = 0;
    while i < code.len() {
        if let Some(end) = literal_end(code, i) {
            i = end;
            continue;
        }
        let word_start = i == 0 || !is_ident(code[i - 1]);
        let kw = ["const", "static"].into_iter().find(|kw| {
            starts_with(code, i, kw) && code.get(i + kw.len()).is_some_and(|c| c.is_whitespace())
        });
        if let (true, Some(kw)) = (word_start, kw) {
            let mut j = skip_whitespace(code, i + kw.len());
            let name_start = j;
            while j < code.len() && is_ident(code[j]) {
                j += 1;
            }
            let name: String = code[name_start..j].iter().collect();
            let mut k = j;
            while k < code.len() && code[k] != '=' && code[k] != ';' {
                k += 1;
            }
            if code.get(k) == Some(&'=') && name != "fn" {
                let mut end = k;
                while end < code.len() && code[end] != ';' {
                    if let Some(lit) = literal_end(code, end) {
                        end = lit;
                    } else {
                        end += 1;
                    }
                }
                let text = string_literals(code, k, end).join(" ");
                if !text.is_empty() {
                    consts.insert(name, text);
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    consts
}

/// Whether `path` is a module file declared under `cfg(test)`: either
/// `#[cfg(test)] mod name;` next to it, or `#[cfg(test)] #[path = "…name.rs"]`.
/// A file only looks like a test file by its name unless a parent says so.
pub fn declared_test_only(path: &std::path::Path) -> bool {
    let (Some(stem), Some(file_name)) = (
        path.file_stem().and_then(|s| s.to_str()),
        path.file_name().and_then(|s| s.to_str()),
    ) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return false;
    };
    let mut parents: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| candidate != path && candidate.extension().is_some_and(|e| e == "rs"))
        .collect();
    if let (Some(grand), Some(name)) = (dir.parent(), dir.file_name()) {
        parents.push(grand.join(format!("{}.rs", name.to_string_lossy())));
    }
    let by_name = format!("mod {stem};");
    let by_path = format!("{file_name}\"]");
    parents.iter().any(|parent| {
        let Ok(text) = std::fs::read_to_string(parent) else {
            return false;
        };
        let text = strip_comments(&text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        [&by_name, &by_path].into_iter().any(|needle| {
            text.match_indices(needle.as_str()).any(|(index, _)| {
                let before = &text[..index];
                let start = before
                    .rfind([';', '}', '{'])
                    .map_or(0, |boundary| boundary + 1);
                let attributes = &before[start..];
                attributes.contains("#[cfg(test)]") || attributes.contains("#[cfg(all(test")
            })
        })
    })
}

/// A function: its name and the character range from `fn` to its closing `}`.
pub struct FnSpan {
    pub name: String,
    pub start: usize,
    pub body_start: usize,
    pub end: usize,
}

/// Every function with a body in comment-free code; nested ones overlap.
pub fn function_spans(code: &[char]) -> Vec<FnSpan> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < code.len() {
        if let Some(end) = literal_end(code, i) {
            i = end;
            continue;
        }
        let word_start = i == 0 || !is_ident(code[i - 1]);
        if word_start
            && starts_with(code, i, "fn")
            && code.get(i + 2).is_some_and(|c| c.is_whitespace())
        {
            let mut j = skip_whitespace(code, i + 2);
            let name_start = j;
            while j < code.len() && is_ident(code[j]) {
                j += 1;
            }
            let name: String = code[name_start..j].iter().collect();
            let mut depth = 0i32;
            let mut body = None;
            while j < code.len() {
                if let Some(end) = literal_end(code, j) {
                    j = end;
                    continue;
                }
                match code[j] {
                    '(' | '[' | '<' => depth += 1,
                    ')' | ']' => depth -= 1,
                    '>' if code.get(j.wrapping_sub(1)) != Some(&'-') => depth -= 1,
                    '{' if depth <= 0 => {
                        body = Some(j);
                        break;
                    }
                    ';' if depth <= 0 => break,
                    _ => {}
                }
                j += 1;
            }
            if let Some(body_start) = body {
                let mut depth = 0usize;
                let mut k = body_start;
                while k < code.len() {
                    if let Some(end) = literal_end(code, k) {
                        k = end;
                        continue;
                    }
                    match code[k] {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    k += 1;
                }
                spans.push(FnSpan {
                    name,
                    start: i,
                    body_start,
                    end: (k + 1).min(code.len()),
                });
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    spans
}

/// The innermost function holding `position`.
pub fn enclosing_fn(spans: &[FnSpan], position: usize) -> Option<&FnSpan> {
    spans
        .iter()
        .filter(|span| span.start <= position && position < span.end)
        .min_by_key(|span| span.end - span.start)
}
