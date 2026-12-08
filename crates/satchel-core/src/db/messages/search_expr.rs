//! Boolean structure of a search query: `OR` and parentheses.
//!
//! The query is expanded into alternatives (disjunctive normal form); each
//! alternative is a plain AND query that `parse_search_query` understands.
//! Implicit AND binds tighter than `OR`, as in Gmail. Everything here works on
//! tokens, so no user text ever reaches SQL from this module.
use super::{tokenize_query, SearchWarningDto};

/// More alternatives than this are cut off with a warning.
const MAX_BRANCHES: usize = 16;
/// Groups nested deeper than this make the query plain text.
const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Tok {
    Atom(String),
    Or,
    Open {
        negated: bool,
    },
    Close,
    /// A `)` with nothing left to close, right behind a real one: `(a OR b))`.
    Stray,
}

/// Splits into atoms, `OR` and group delimiters. A `(` only opens a group at
/// the start of a word and a `)` only closes one that is open and sits outside
/// a quoted phrase, so `f(x)`, `"a (b)"` and a stray `:)` stay ordinary text.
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
        // An odd number of quotes means the word ends inside a phrase, so none
        // of its `)` can close a group. Counted once: the loop stays linear.
        if rest.matches('"').count() % 2 == 0 {
            while depth > closes && rest.ends_with(')') {
                rest = &rest[..rest.len() - 1];
                closes += 1;
            }
        }
        let mut strays = 0;
        if closes > 0 && rest.matches('"').count() % 2 == 0 {
            while rest.ends_with(')') && !rest.contains('(') {
                rest = &rest[..rest.len() - 1];
                strays += 1;
            }
        }
        if !rest.is_empty() {
            out.push(Tok::Atom(rest.to_string()));
        }
        for _ in 0..closes {
            out.push(Tok::Close);
            depth -= 1;
        }
        out.extend(std::iter::repeat_n(Tok::Stray, strays));
    }
    out
}

type Dnf = Vec<Vec<String>>;

#[derive(Default)]
struct Expander {
    tokens: Vec<Tok>,
    pos: usize,
    depth: usize,
    /// A group never closed, or nested too deep: the query is not trusted as
    /// boolean and falls back to plain words.
    unbalanced: bool,
    too_deep: bool,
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

    fn cap(&mut self, branches: &mut Dnf) {
        if branches.len() > MAX_BRANCHES {
            branches.truncate(MAX_BRANCHES);
            self.warn("too_complex");
        }
    }

    fn or(&mut self) -> Dnf {
        let mut branches = Vec::new();
        loop {
            let conj = self.and();
            branches.extend(conj.into_iter().filter(|conj| !conj.is_empty()));
            // Stop growing as soon as the cap is crossed.
            self.cap(&mut branches);
            if self.tokens.get(self.pos) == Some(&Tok::Or) {
                self.pos += 1;
            } else {
                break;
            }
        }
        branches
    }

    fn and(&mut self) -> Dnf {
        let mut acc: Dnf = vec![Vec::new()];
        while let Some(tok) = self.tokens.get(self.pos).cloned() {
            match tok {
                Tok::Or | Tok::Close => break,
                Tok::Stray => {
                    self.pos += 1;
                    self.unbalanced = true;
                }
                Tok::Atom(atom) => {
                    self.pos += 1;
                    for conj in &mut acc {
                        conj.push(atom.clone());
                    }
                }
                Tok::Open { negated } => {
                    self.pos += 1;
                    if self.depth >= MAX_DEPTH {
                        self.too_deep = true;
                        // Nothing below this point is parsed.
                        self.pos = self.tokens.len();
                        break;
                    }
                    self.depth += 1;
                    let inner = self.or();
                    self.depth -= 1;
                    if self.tokens.get(self.pos) == Some(&Tok::Close) {
                        self.pos += 1;
                    } else {
                        self.unbalanced = true;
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

    /// `-(a OR b)` is `-a -b`; the dash stays on each term, so the parser
    /// negates operators (`-is:read`) as predicates and words as exclusions.
    /// Only groups of single terms negate cleanly; anything else is dropped
    /// with a warning rather than inverted wrongly.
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
        tokens: tokens.clone(),
        ..Expander::default()
    };
    let mut branches = expander.or();
    if expander.unbalanced || expander.too_deep {
        // Plain words: every term, no OR and no grouping.
        expander.warn(if expander.too_deep {
            "too_complex"
        } else {
            "unbalanced"
        });
        let words: Vec<String> = tokens
            .into_iter()
            .filter_map(|tok| match tok {
                Tok::Atom(atom) => Some(atom),
                _ => None,
            })
            .collect();
        return Expansion {
            branches: vec![words.join(" ")],
            warnings: expander.warnings,
        };
    }
    if branches.is_empty() {
        branches.push(Vec::new());
    }
    Expansion {
        branches: branches.into_iter().map(|conj| conj.join(" ")).collect(),
        warnings: expander.warnings,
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
    fn a_quoted_value_does_not_swallow_the_closing_parenthesis() {
        assert_eq!(
            branches(r#"(from:ann OR subject:"Board meeting") is:unread"#),
            vec![
                r#"from:ann is:unread"#.to_string(),
                r#"subject:"Board meeting" is:unread"#.to_string()
            ]
        );
        // A `)` inside the phrase stays part of it.
        assert_eq!(
            branches(r#"(subject:"a)" OR b)"#),
            vec![r#"subject:"a)""#.to_string(), "b".to_string()]
        );
        assert_eq!(branches(r#"("x y")"#), vec![r#""x y""#.to_string()]);
    }

    #[test]
    fn negation_keeps_the_dash_on_operators_and_words() {
        assert_eq!(branches("a OR -b"), vec!["a", "-b"]);
        assert_eq!(branches("x -(a OR b)"), vec!["x -a -b"]);
        assert_eq!(
            branches("-(is:read OR is:done) from:x"),
            vec!["-is:read -is:done from:x"]
        );
        let exp = expand_search_query("-(a b OR c)");
        assert_eq!(exp.branches, vec![String::new()]);
        assert_eq!(exp.warnings[0].value, "negated_group");
    }

    #[test]
    fn dangling_operators_and_empty_groups_degrade() {
        assert_eq!(branches("a OR"), vec!["a"]);
        assert_eq!(branches("OR a"), vec!["a"]);
        assert_eq!(branches("a OR OR b"), vec!["a", "b"]);
        assert_eq!(branches("a OR b)"), vec!["a", "b)"]);
        assert_eq!(branches("()"), vec![String::new()]);
        assert_eq!(branches("or lowercase"), vec!["or lowercase"]);
    }

    #[test]
    fn an_unclosed_group_is_plain_text() {
        let exp = expand_search_query("(a OR b");
        assert_eq!(exp.branches, vec!["a b"]);
        assert_eq!(exp.warnings[0].value, "unbalanced");
        let exp = expand_search_query("x (from:a (b OR c) d");
        assert_eq!(exp.branches, vec!["x from:a b c d"]);
        assert_eq!(exp.warnings[0].value, "unbalanced");
    }

    #[test]
    fn explosion_is_capped_with_a_warning() {
        let raw = "(a OR b) (c OR d) (e OR f) (g OR h) (i OR j)";
        let exp = expand_search_query(raw);
        assert_eq!(exp.branches.len(), MAX_BRANCHES);
        assert_eq!(exp.warnings[0].value, "too_complex");
        let many = (0..2000)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let exp = expand_search_query(&many);
        assert_eq!(exp.branches.len(), MAX_BRANCHES);
    }

    #[test]
    fn deep_nesting_is_bounded_before_it_recurses() {
        let depth = 200_000;
        let raw = format!("{}a{}", "(".repeat(depth), ")".repeat(depth));
        // Tokenizing keeps one word; build spaced nesting too.
        let spaced = format!("{} a {}", "( ".repeat(depth), ") ".repeat(depth));
        for query in [raw, spaced] {
            let exp = expand_search_query(&query);
            assert_eq!(
                exp.warnings.last().map(|w| w.value.as_str()),
                Some("too_complex")
            );
            assert_eq!(exp.branches.len(), 1);
        }
    }

    #[test]
    fn a_stray_closing_bracket_is_reported_but_f_of_x_stays_a_word() {
        for raw in ["(pizza OR lunch))", "(a OR b)) c"] {
            let expansion = expand_search_query(raw);
            assert_eq!(expansion.warnings.len(), 1, "{raw}");
            assert_eq!(expansion.warnings[0].value, "unbalanced");
        }
        assert!(expand_search_query("f(x) pizza").warnings.is_empty());
        assert!(expand_search_query("(f(x) OR pizza)").warnings.is_empty());
        assert!(expand_search_query("pizza :) OR lunch").warnings.is_empty());
        assert_eq!(
            expand_search_query("(pizza OR lunch))").branches,
            vec!["pizza lunch"]
        );
    }
}
