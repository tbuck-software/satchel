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

fn tokens(text: &str) -> Vec<&str> {
    text.split(|ch: char| !is_ident(ch))
        .filter(|t| !t.is_empty())
        .collect()
}

/// Names a `use` statement of `sqlx` brings in that run SQL, by the name they
/// are called under.
fn imported_query_names(statement: &str) -> Vec<String> {
    let words = tokens(statement);
    if !words.contains(&"sqlx") {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    if statement.contains('*') {
        names.extend(SQLX_QUERY_NAMES.iter().map(|name| name.to_string()));
    }
    for (index, word) in words.iter().enumerate() {
        if !SQLX_QUERY_NAMES.contains(word) {
            continue;
        }
        if words.get(index + 1) == Some(&"as") {
            if let Some(alias) = words.get(index + 2) {
                names.push((*alias).to_string());
            }
        } else {
            names.push((*word).to_string());
        }
    }
    names
}

/// Blank every `use …;` statement; the names they import that run SQL come
/// back as the second value.
fn split_uses(code: &str) -> (String, Vec<String>) {
    let c: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut names = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let word_start = i == 0 || !is_ident(c[i - 1]);
        if word_start
            && starts_with(&c, i, "use")
            && c.get(i + 3).is_some_and(|ch| ch.is_whitespace())
        {
            let mut end = i;
            while end < c.len() && c[end] != ';' {
                end += 1;
            }
            let statement: String = c[i..end.min(c.len())].iter().collect();
            names.extend(imported_query_names(&statement));
            out.push(' ');
            i = (end + 1).min(c.len());
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    (out, names)
}

/// Calls of `name` as a bare function or macro: not a path tail, not a method.
fn bare_calls(code: &str, name: &str) -> usize {
    let c: Vec<char> = code.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i + n.len() <= c.len() {
        if c[i..i + n.len()] == n[..] && (i == 0 || !is_ident(c[i - 1])) {
            let mut before = i;
            while before > 0 && c[before - 1].is_whitespace() {
                before -= 1;
            }
            let qualified = before > 0 && matches!(c[before - 1], ':' | '.');
            let after = skip_whitespace(&c, i + n.len());
            let called =
                matches!(c.get(after), Some('(') | Some('!')) || starts_with(&c, after, "::<");
            if !qualified && called && !c.get(i + n.len()).is_some_and(|ch| is_ident(*ch)) {
                count += 1;
            }
        }
        i += 1;
    }
    count
}

/// Places in `source` (a whole file) that run SQL through sqlx outside test
/// code: `sqlx::query*` paths and macros, `QueryBuilder::`, and the same
/// functions called by an imported name.
pub fn sql_call_sites(source: &str) -> usize {
    let (code, imported) = split_uses(&production_code(source));
    let paths = code.matches("sqlx::query").count()
        + code.matches("sqlx::raw_sql").count()
        + code.matches("QueryBuilder::").count();
    let mut seen = std::collections::BTreeSet::new();
    let bare: usize = imported
        .into_iter()
        .filter(|name| seen.insert(name.clone()))
        .map(|name| bare_calls(&code, &name))
        .sum();
    paths + bare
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
