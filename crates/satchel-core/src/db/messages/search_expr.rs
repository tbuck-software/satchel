//! Boolean structure of a search query: `OR` and parentheses.
//!
//! The query is expanded into alternatives (disjunctive normal form); each
//! alternative is a plain AND query that `parse_search_query` understands.
//! Implicit AND binds tighter than `OR`, as in Gmail. Everything here works on
//! tokens, so no user text ever reaches SQL from this module.
use super::{tokenize_query, SearchWarningDto};

/// More alternatives than this are cut off with a warning.
const MAX_BRANCHES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Tok {
    Atom(String),
    Or,
    Open { negated: bool },
    Close,
}

/// Splits into atoms, `OR` and group delimiters. A `(` only opens a group at
/// the start of a word and a `)` only closes one that is open, so `f(x)` and
/// a stray `:)` stay ordinary text.
pub(super) fn lex(raw: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    for word in tokenize_query(raw) {
        if word == "OR" {
            out.push(Tok::Or);
            continue;
        }
        let mut rest = word.as_str();
        loop {
            if let Some(next) = rest.strip_prefix("-(") {
                out.push(Tok::Open { negated: true });
                depth += 1;
                rest = next;
            } else if let Some(next) = rest.strip_prefix('(') {
                out.push(Tok::Open { negated: false });
                depth += 1;
                rest = next;
            } else {
                break;
            }
        }
        let mut closes = 0;
        while depth > closes && rest.ends_with(')') && !rest.ends_with("\")") {
            rest = &rest[..rest.len() - 1];
            closes += 1;
        }
        // A quote that ends in `)` inside a phrase is not a close either.
        if !rest.is_empty() {
            out.push(Tok::Atom(rest.to_string()));
        }
        for _ in 0..closes {
            out.push(Tok::Close);
            depth -= 1;
        }
    }
    out
}

type Dnf = Vec<Vec<String>>;

struct Expander {
    tokens: Vec<Tok>,
    pos: usize,
    warnings: Vec<SearchWarningDto>,
}

impl Expander {
    fn warn(&mut self, value: &str) {
        if !self.warnings.iter().any(|w| w.value == value) {
            self.warnings.push(SearchWarningDto {
                operator: "or".into(),
                value: value.into(),
            });
        }
    }

    fn or(&mut self) -> Dnf {
        let mut branches = Vec::new();
        loop {
            let conj = self.and();
            branches.extend(conj);
            if self.tokens.get(self.pos) == Some(&Tok::Or) {
                self.pos += 1;
            } else {
                break;
            }
        }
        // An empty side (`a OR`, `OR b`, `()`) adds no alternative.
        branches.retain(|conj| !conj.is_empty());
        if branches.len() > MAX_BRANCHES {
            branches.truncate(MAX_BRANCHES);
            self.warn("too_complex");
        }
        branches
    }

    fn and(&mut self) -> Dnf {
        let mut acc: Dnf = vec![Vec::new()];
        while let Some(tok) = self.tokens.get(self.pos).cloned() {
            match tok {
                Tok::Or | Tok::Close => break,
                Tok::Atom(atom) => {
                    self.pos += 1;
                    for conj in &mut acc {
                        conj.push(atom.clone());
                    }
                }
                Tok::Open { negated } => {
                    self.pos += 1;
                    let inner = self.or();
                    if self.tokens.get(self.pos) == Some(&Tok::Close) {
                        self.pos += 1;
                    }
                    let inner = if negated { self.negate(inner) } else { inner };
                    if inner.is_empty() {
                        continue;
                    }
                    let mut next = Vec::new();
                    'product: for left in &acc {
                        for right in &inner {
                            if next.len() >= MAX_BRANCHES {
                                self.warn("too_complex");
                                break 'product;
                            }
                            let mut conj = left.clone();
                            conj.extend(right.iter().cloned());
                            next.push(conj);
                        }
                    }
                    acc = next;
                }
            }
        }
        acc
    }

    /// `-(a OR b)` is `-a -b`. Only groups of single terms negate cleanly;
    /// anything else is dropped with a warning rather than inverted wrongly.
    fn negate(&mut self, inner: Dnf) -> Dnf {
        if inner.iter().all(|conj| conj.len() == 1) {
            let negated: Vec<String> = inner
                .into_iter()
                .flatten()
                .map(|atom| match atom.strip_prefix('-') {
                    Some(plain) => plain.to_string(),
                    None => format!("-{atom}"),
                })
                .collect();
            return if negated.is_empty() {
                Vec::new()
            } else {
                vec![negated]
            };
        }
        self.warn("negated_group");
        Vec::new()
    }
}

#[derive(Debug, Default)]
pub(super) struct Expansion {
    /// Raw AND queries, one per alternative. A query without `OR` or groups
    /// comes back unchanged as the only entry.
    pub branches: Vec<String>,
    pub warnings: Vec<SearchWarningDto>,
}

pub(super) fn expand_search_query(raw: &str) -> Expansion {
    let tokens = lex(raw);
    if !tokens
        .iter()
        .any(|tok| matches!(tok, Tok::Or | Tok::Open { .. }))
    {
        return Expansion {
            branches: vec![raw.to_string()],
            warnings: Vec::new(),
        };
    }
    let mut expander = Expander {
        tokens,
        pos: 0,
        warnings: Vec::new(),
    };
    let mut branches = expander.or();
    // A stray `)` cannot occur (the lexer only closes open groups); leftovers
    // after a top-level close are appended as one more AND.
    if branches.is_empty() {
        branches.push(Vec::new());
    }
    Expansion {
        branches: branches.into_iter().map(|conj| conj.join(" ")).collect(),
        warnings: expander.warnings,
    }
}

#[derive(Clone, Copy)]
pub enum RemoteDialect {
    Gmail,
    Graph,
}

/// Rewrites a query for the provider's own search: local-only operators are
/// dropped and the rest is mapped to the provider's spelling. Dropped terms
/// only widen the server result; local matches are filtered out afterwards.
pub fn remote_search_query(raw: &str, dialect: RemoteDialect) -> String {
    #[derive(PartialEq)]
    enum Item {
        Or,
        Open(&'static str),
        Close,
        Atom(String),
    }
    let mut items = Vec::new();
    for tok in lex(raw) {
        match tok {
            Tok::Or => items.push(Item::Or),
            Tok::Open { negated } => items.push(Item::Open(match (dialect, negated) {
                (RemoteDialect::Gmail, true) => "-(",
                (RemoteDialect::Graph, true) => "NOT (",
                (_, false) => "(",
            })),
            Tok::Close => items.push(Item::Close),
            Tok::Atom(atom) => {
                let (negated, body) = match atom.strip_prefix('-') {
                    Some(body) if !body.is_empty() => (true, body),
                    _ => (false, atom.as_str()),
                };
                let Some(mapped) = map_remote_atom(body, dialect) else {
                    continue;
                };
                items.push(Item::Atom(match (dialect, negated) {
                    (RemoteDialect::Gmail, true) => format!("-{mapped}"),
                    (RemoteDialect::Graph, true) => format!("NOT {mapped}"),
                    (_, false) => mapped,
                }));
            }
        }
    }
    // Dropping atoms can leave dangling `OR`s and empty groups behind.
    loop {
        let before = items.len();
        let mut i = 0;
        while i < items.len() {
            let after_gap = i == 0 || matches!(items[i - 1], Item::Or | Item::Open(_));
            let before_gap = i + 1 == items.len() || matches!(items[i + 1], Item::Or | Item::Close);
            if items[i] == Item::Or && (after_gap || before_gap) {
                items.remove(i);
            } else if matches!(items[i], Item::Open(_)) && items.get(i + 1) == Some(&Item::Close) {
                items.drain(i..i + 2);
            } else {
                i += 1;
            }
        }
        if items.len() == before {
            break;
        }
    }
    let mut out = String::new();
    for item in &items {
        let (text, glue) = match item {
            Item::Or => ("OR", false),
            Item::Open(open) => (*open, false),
            Item::Close => (")", true),
            Item::Atom(atom) => (atom.as_str(), false),
        };
        if !(glue || out.is_empty() || out.ends_with('(')) {
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

fn map_remote_atom(atom: &str, dialect: RemoteDialect) -> Option<String> {
    let Some((name, value)) = atom.split_once(':') else {
        return Some(atom.to_string());
    };
    let lower = name.to_ascii_lowercase();
    let value_lower = value.to_ascii_lowercase();
    match (dialect, lower.as_str()) {
        // Not understood by any provider; applied locally.
        (_, "account") => None,
        (RemoteDialect::Gmail, "is") if value_lower == "done" => None,
        (RemoteDialect::Gmail, "in")
            if matches!(
                value_lower.as_str(),
                "todo" | "waiting" | "aside" | "later" | "done" | "snoozed"
            ) =>
        {
            None
        }
        (RemoteDialect::Gmail, _) => Some(atom.to_string()),
        (RemoteDialect::Graph, "from" | "to" | "cc" | "subject") => {
            (!value.is_empty()).then(|| atom.to_string())
        }
        (RemoteDialect::Graph, "has") if value_lower == "attachment" => {
            Some("hasattachments:true".into())
        }
        (RemoteDialect::Graph, "filename") => {
            (!value.is_empty()).then(|| format!("attachment:{value}"))
        }
        (RemoteDialect::Graph, "larger") => {
            super::parse_search_size(value).map(|bytes| format!("size>{bytes}"))
        }
        (RemoteDialect::Graph, "smaller") => {
            super::parse_search_size(value).map(|bytes| format!("size<{bytes}"))
        }
        (RemoteDialect::Graph, "after" | "newer_than") => {
            super::search_day(value).map(|day| format!("received>={day}"))
        }
        (RemoteDialect::Graph, "before" | "older_than") => {
            super::search_day(value).map(|day| format!("received<{day}"))
        }
        // Other operators have no KQL spelling: drop them instead of sending
        // them as words that no mail contains.
        (RemoteDialect::Graph, "in" | "is" | "has") => None,
        (RemoteDialect::Graph, _) => Some(atom.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branches(raw: &str) -> Vec<String> {
        expand_search_query(raw).branches
    }

    #[test]
    fn plain_queries_pass_through_unchanged() {
        assert_eq!(branches("from:a  invoice"), vec!["from:a  invoice"]);
        assert_eq!(branches("f(x) :)"), vec!["f(x) :)"]);
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert_eq!(
            branches("a b OR c d"),
            vec!["a b".to_string(), "c d".to_string()]
        );
    }

    #[test]
    fn groups_distribute() {
        assert_eq!(
            branches("from:x (a OR b)"),
            vec!["from:x a".to_string(), "from:x b".to_string()]
        );
        assert_eq!(
            branches("(a OR b) (c OR d)"),
            vec!["a c", "a d", "b c", "b d"]
        );
    }

    #[test]
    fn phrases_and_operator_values_keep_their_quotes_and_or_inside_is_text() {
        assert_eq!(
            branches(r#"subject:"a OR b" OR "x (y)""#),
            vec![r#"subject:"a OR b""#.to_string(), r#""x (y)""#.to_string()]
        );
    }

    #[test]
    fn negation_works_inside_alternatives() {
        assert_eq!(branches("a OR -b"), vec!["a", "-b"]);
        assert_eq!(branches("x -(a OR b)"), vec!["x -a -b"]);
        let exp = expand_search_query("-(a b OR c)");
        assert!(exp.branches.iter().all(|b| b.is_empty()) || exp.branches == vec![String::new()]);
        assert_eq!(exp.warnings[0].value, "negated_group");
    }

    #[test]
    fn malformed_input_degrades() {
        assert_eq!(branches("a OR"), vec!["a"]);
        assert_eq!(branches("OR a"), vec!["a"]);
        assert_eq!(branches("a OR OR b"), vec!["a", "b"]);
        assert_eq!(branches("(a OR b"), vec!["a", "b"]);
        assert_eq!(branches("a OR b)"), vec!["a", "b)"]);
        assert_eq!(branches("()"), vec![String::new()]);
        assert_eq!(branches("or lowercase"), vec!["or lowercase"]);
    }

    #[test]
    fn explosion_is_capped_with_a_warning() {
        let raw = "(a OR b) (c OR d) (e OR f) (g OR h) (i OR j)";
        let exp = expand_search_query(raw);
        assert_eq!(exp.branches.len(), MAX_BRANCHES);
        assert_eq!(exp.warnings[0].value, "too_complex");
    }

    #[test]
    fn gmail_dialect_keeps_syntax_and_drops_local_only_operators() {
        let q = remote_search_query(
            "(from:a OR account:work) larger:5M is:done -spam",
            RemoteDialect::Gmail,
        );
        assert_eq!(q, "(from:a) larger:5M -spam");
    }

    #[test]
    fn graph_dialect_maps_to_kql() {
        let q = remote_search_query(
            "from:a has:attachment filename:*.pdf larger:1k OR -x is:unread",
            RemoteDialect::Graph,
        );
        assert_eq!(
            q,
            "from:a hasattachments:true attachment:*.pdf size>1024 OR NOT x"
        );
    }
}
