//! One AND query of the search language: free text plus operator
//! constraints, each of which may be negated. Every constraint is kept (a
//! second `larger:` narrows, it never replaces the first) and becomes one
//! bound-parameter SQL term; user text never reaches the SQL string.
use sqlx::{QueryBuilder, Sqlite};

use crate::workflow::remote_marker::{GMAIL_LABEL_DONE, GMAIL_LABEL_SNOOZED};

use super::{build_fts_exclusion, build_fts_query, tokenize_query, unquote, SearchWarningDto};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Pred {
    From(String),
    To(String),
    Cc(String),
    Subject(String),
    /// Workflow state, folder type or `later`; validated at parse time.
    In(String),
    HasAttachment,
    Unread,
    Read,
    Starred,
    /// `is:done` / `is:snoozed`.
    State(String),
    Before(String),
    After(String),
    Account(String),
    /// `Account` resolved to account ids before SQL is built (`resolve_accounts`).
    AccountIds(Vec<String>),
    Filename(String),
    List(String),
    Larger(i64),
    Smaller(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Constraint {
    pub negated: bool,
    pub pred: Pred,
}

#[derive(Debug, Default)]
pub(super) struct ParsedSearchQuery {
    pub text_terms: Vec<String>,
    /// `-term` tokens: hits matching any of these are excluded. Unbounded on
    /// their own, so they neither constrain (`has_filters`) nor fill an
    /// otherwise empty query (`is_empty`).
    pub excluded_terms: Vec<String>,
    pub constraints: Vec<Constraint>,
    /// Operators that were recognized but ignored (unknown or invalid value).
    /// Not a constraint — deliberately absent from `has_filters`/`is_empty`.
    pub warnings: Vec<SearchWarningDto>,
}

impl ParsedSearchQuery {
    /// True when at least one operator constrains the result set, independent
    /// of free-text terms.
    pub fn has_filters(&self) -> bool {
        !self.constraints.is_empty()
    }

    pub fn has(&self, pred: &Pred) -> bool {
        self.constraints
            .iter()
            .any(|c| !c.negated && &c.pred == pred)
    }

    /// True when the user typed nothing that constrains the result set — e.g.
    /// only whitespace, or a bare `from:` with no value.
    pub fn is_empty(&self) -> bool {
        self.text_terms.is_empty() && !self.has_filters()
    }

    /// Flag-only searches can start from the much smaller thread projection.
    /// Keeping this deliberately narrow avoids changing the semantics of
    /// message-level operators such as `from:` or `before:`.
    pub fn has_only_thread_flags(&self) -> bool {
        !self.constraints.is_empty()
            && self.excluded_terms.is_empty()
            && self.constraints.iter().all(|c| {
                !c.negated && matches!(c.pred, Pred::HasAttachment | Pred::Unread | Pred::Starred)
            })
    }
}

fn warn(parsed: &mut ParsedSearchQuery, operator: &str, value: &str) {
    parsed.warnings.push(SearchWarningDto {
        operator: operator.into(),
        value: value.into(),
    });
}

pub(super) fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    for token in tokenize_query(raw) {
        let token = token.as_str();
        let (negated, body) = match token.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, token),
        };
        if body.is_empty() {
            continue;
        }
        let Some((name, value)) = body.split_once(':').filter(|(name, _)| is_operator(name)) else {
            let clean = body.trim();
            if negated {
                parsed.excluded_terms.push(clean.to_string());
            } else if !clean.is_empty() {
                parsed.text_terms.push(clean.to_string());
            }
            continue;
        };
        if let Some(pred) = parse_operator(&mut parsed, name, value) {
            parsed.constraints.push(Constraint { negated, pred });
        }
    }
    parsed
}

const OPERATORS: [&str; 16] = [
    "from",
    "to",
    "cc",
    "subject",
    "in",
    "has",
    "is",
    "before",
    "after",
    "account",
    "filename",
    "list",
    "larger",
    "smaller",
    "newer_than",
    "older_than",
];

fn is_operator(name: &str) -> bool {
    !name.is_empty() && OPERATORS.contains(&name)
}

/// The predicate for `name:value`, or `None` (with a warning when the value
/// was given but unusable).
fn parse_operator(parsed: &mut ParsedSearchQuery, name: &str, value: &str) -> Option<Pred> {
    match name {
        "from" | "to" | "cc" | "subject" | "account" | "list" => {
            let value = unquote(value).to_lowercase();
            if value.is_empty() {
                return None;
            }
            Some(match name {
                "from" => Pred::From(value),
                "to" => Pred::To(value),
                "cc" => Pred::Cc(value),
                "subject" => Pred::Subject(value),
                "account" => Pred::Account(value),
                _ => Pred::List(value),
            })
        }
        "filename" => {
            let value = unquote(value);
            (!value.is_empty()).then_some(Pred::Filename(value))
        }
        "in" => {
            if value.is_empty() {
                return None;
            }
            let value = value.to_lowercase();
            match value.as_str() {
                // Workflow states and folder types; must match `push_pred`.
                "inbox" | "todo" | "waiting" | "aside" | "done" | "snoozed" | "later" | "sent"
                | "drafts" | "trash" | "archive" | "spam" => Some(Pred::In(value)),
                _ => {
                    warn(parsed, "in", &value);
                    None
                }
            }
        }
        "has" => {
            if value.eq_ignore_ascii_case("attachment") {
                Some(Pred::HasAttachment)
            } else {
                if !value.is_empty() {
                    warn(parsed, "has", &value.to_lowercase());
                }
                None
            }
        }
        "is" => match value.to_ascii_lowercase().as_str() {
            "unread" => Some(Pred::Unread),
            "read" => Some(Pred::Read),
            "starred" | "flagged" => Some(Pred::Starred),
            state @ ("done" | "snoozed") => Some(Pred::State(state.to_string())),
            "" => None,
            other => {
                warn(parsed, "is", other);
                None
            }
        },
        "before" | "after" => {
            let date = parse_search_date(value);
            if date.is_none() && !value.trim().is_empty() {
                warn(parsed, name, value);
            }
            date.map(|date| {
                if name == "before" {
                    Pred::Before(date)
                } else {
                    Pred::After(date)
                }
            })
        }
        "newer_than" | "older_than" => {
            let date = parse_search_age(value);
            if date.is_none() && !value.trim().is_empty() {
                warn(parsed, name, value);
            }
            date.map(|date| {
                if name == "older_than" {
                    Pred::Before(date)
                } else {
                    Pred::After(date)
                }
            })
        }
        "larger" | "smaller" => {
            let size = parse_search_size(value);
            if size.is_none() && !value.trim().is_empty() {
                warn(parsed, name, value);
            }
            size.map(|size| {
                if name == "larger" {
                    Pred::Larger(size)
                } else {
                    Pred::Smaller(size)
                }
            })
        }
        _ => None,
    }
}

/// `5M`, `200k`, `1.5g`, `2048` → bytes (binary multiples, optional `b`).
pub(super) fn parse_search_size(raw: &str) -> Option<i64> {
    let lower = raw.trim().to_ascii_lowercase();
    let lower = lower.strip_suffix('b').unwrap_or(&lower);
    let (number, factor) = match lower.chars().last()? {
        'k' => (&lower[..lower.len() - 1], 1u64 << 10),
        'm' => (&lower[..lower.len() - 1], 1 << 20),
        'g' => (&lower[..lower.len() - 1], 1 << 30),
        _ => (lower, 1),
    };
    let value: f64 = number.trim().parse().ok()?;
    let bytes = value * factor as f64;
    (bytes.is_finite() && (0.0..9.0e15).contains(&bytes)).then_some(bytes as i64)
}

/// `7d`, `2w`, `1m`, `1y` only: unlike `before:`, an age is never a date.
pub(super) fn parse_search_age(raw: &str) -> Option<String> {
    let value = raw.trim();
    let digits = value.get(..value.len().checked_sub(1)?)?;
    if digits.is_empty()
        || !digits.chars().all(|c| c.is_ascii_digit())
        || !matches!(
            value.chars().last()?.to_ascii_lowercase(),
            'd' | 'w' | 'm' | 'y'
        )
    {
        return None;
    }
    parse_relative_date(value)
}

/// `LIKE` pattern for a user value. `%`, `_` and `\` are literal; with
/// `wildcards`, `*` and `?` match any run and one character. Without a
/// wildcard the value matches anywhere. Use with `ESCAPE '\'`.
pub(super) fn like_pattern(value: &str, wildcards: bool) -> String {
    let mut out = String::new();
    let mut has_wildcard = false;
    for ch in value.chars() {
        match ch {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '*' if wildcards => {
                has_wildcard = true;
                out.push('%');
            }
            '?' if wildcards => {
                has_wildcard = true;
                out.push('_');
            }
            _ => out.push(ch),
        }
    }
    if has_wildcard {
        out
    } else {
        format!("%{out}%")
    }
}

pub(super) fn parse_search_date(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return midnight_utc(date);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(dt.with_timezone(&chrono::Utc).to_rfc3339());
    }
    parse_relative_date(value)
}

/// `heute`, `gestern` and `<n><d|w|m|y>` (e.g. `7d`, `2w`), counted back from
/// today. Months and years are approximated as 30/365 days — for a search
/// window that is precise enough. An age that leaves the calendar (before year
/// 1) is no date.
fn parse_relative_date(value: &str) -> Option<String> {
    use chrono::Datelike;
    let lower = value.to_ascii_lowercase();
    let today = chrono::Utc::now().date_naive();

    let date = match lower.as_str() {
        "heute" | "today" => today,
        "gestern" | "yesterday" => today - chrono::Duration::days(1),
        _ => {
            let unit = lower.chars().last()?;
            let amount: i64 = lower.get(..lower.len() - 1)?.parse().ok()?;
            let per_unit = match unit {
                'd' => 1,
                'w' => 7,
                'm' => 30,
                'y' => 365,
                _ => return None,
            };
            let days = amount.checked_mul(per_unit)?;
            today.checked_sub_signed(chrono::Duration::try_days(days)?)?
        }
    };
    if date.year() < 1 {
        return None;
    }
    midnight_utc(date)
}

fn midnight_utc(date: chrono::NaiveDate) -> Option<String> {
    let dt = date.and_hms_opt(0, 0, 0)?;
    Some(chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(dt, chrono::Utc).to_rfc3339())
}

/// The message size: the stored source size, else what the provider reported
/// at ingest, else the attachments' total. Unknown stays NULL and matches
/// neither bound.
const SIZE_SQL: &str = "COALESCE(m.raw_size, m.provider_size,
    (SELECT SUM(att.size) FROM attachments att WHERE att.message_id = m.id))";

/// The bare predicate of one constraint (no `AND`).
fn push_pred(query: &mut QueryBuilder<'_, Sqlite>, pred: &Pred, cc_index_ready: bool) {
    match pred {
        Pred::From(from) => {
            let looks_like_full_address = from.contains('@')
                && from
                    .rsplit('@')
                    .next()
                    .is_some_and(|domain| domain.contains('.'));
            if looks_like_full_address {
                // A complete address (the contact-search hot path) matches
                // exactly via idx_messages_from_address_nocase.
                query.push("m.from_address = ");
                query.push_bind(from.to_string());
                query.push(" COLLATE NOCASE");
            } else {
                // Address fragment OR display name: `from:"Mara Vogel"` must
                // work even though the name never appears in the address.
                let pattern = like_pattern(from, false);
                query.push("(m.from_address LIKE ");
                query.push_bind(pattern.clone());
                query.push(" ESCAPE '\\' OR m.from_name LIKE ");
                query.push_bind(pattern);
                query.push(" ESCAPE '\\')");
            }
        }
        Pred::To(to) => push_recipient_filter(query, "messages_fts", "to_addresses", to),
        Pred::Cc(cc) => {
            if cc_index_ready {
                push_recipient_filter(query, "message_cc_fts", "cc_addresses", cc);
            } else {
                query.push("m.cc_addresses LIKE ");
                query.push_bind(like_pattern(cc, false));
                query.push(" ESCAPE '\\'");
            }
        }
        Pred::Subject(subject) => {
            query.push("m.subject LIKE ");
            query.push_bind(like_pattern(subject, false));
            query.push(" ESCAPE '\\'");
        }
        Pred::In(state) => match state.as_str() {
            "inbox" | "todo" | "waiting" | "aside" | "done" | "snoozed" => {
                query.push("t.workflow_state = ");
                query.push_bind(state.clone());
            }
            crate::db::threads::LATER_VIEW => {
                query.push("t.workflow_state IN ('snoozed', 'waiting')");
            }
            _ => {
                query.push(
                    "EXISTS (SELECT 1 FROM folders f
                        WHERE f.id = m.folder_id AND f.folder_type = ",
                );
                query.push_bind(state.clone());
                query.push(")");
            }
        },
        Pred::HasAttachment => {
            query.push("(m.has_attachments = 1 OR COALESCE(t.has_attachments, 0) = 1)");
        }
        Pred::Unread => {
            query.push("m.is_read = 0");
        }
        Pred::Read => {
            query.push("m.is_read = 1");
        }
        Pred::Starred => {
            query.push("(m.is_starred = 1 OR COALESCE(t.is_starred, 0) = 1)");
        }
        Pred::State(state) => {
            query.push("t.workflow_state = ");
            query.push_bind(state.clone());
        }
        Pred::Before(date) => {
            query.push("m.date < ");
            query.push_bind(date.clone());
        }
        Pred::After(date) => {
            query.push("m.date >= ");
            query.push_bind(date.clone());
        }
        Pred::AccountIds(ids) => {
            query.push("m.account_id IN (SELECT value FROM json_each(");
            query.push_bind(serde_json::to_string(ids).unwrap_or_else(|_| "[]".into()));
            query.push("))");
        }
        // Always resolved first; matches nothing rather than everything.
        Pred::Account(_) => {
            query.push("0");
        }
        Pred::Filename(filename) => {
            query.push(
                "EXISTS (SELECT 1 FROM attachments att
                    WHERE att.message_id = m.id AND att.filename LIKE ",
            );
            query.push_bind(like_pattern(filename, true));
            query.push(" ESCAPE '\\')");
        }
        Pred::List(list) => {
            query.push("m.list_id LIKE ");
            query.push_bind(like_pattern(list, false));
            query.push(" ESCAPE '\\'");
        }
        Pred::Larger(bytes) => {
            query.push(format!("{SIZE_SQL} > "));
            query.push_bind(*bytes);
        }
        Pred::Smaller(bytes) => {
            query.push(format!("{SIZE_SQL} < "));
            query.push_bind(*bytes);
        }
    }
}

/// Whole address tokens: `to:ann` finds `ann@…` and `ann.meier@…`, not `joann@…`.
fn push_recipient_filter(
    query: &mut QueryBuilder<'_, Sqlite>,
    table: &'static str,
    column: &'static str,
    term: &str,
) {
    let cleaned = term.replace('"', "");
    if !cleaned.chars().any(char::is_alphanumeric) {
        query.push("0");
        return;
    }
    query.push(format!(
        "m.rowid IN (SELECT rowid FROM {table} WHERE {table} MATCH "
    ));
    query.push_bind(format!("{column} : \"{cleaned}\""));
    query.push(")");
}

/// The constraints of one AND query, each as ` AND …`. `with_text` adds the
/// free text as a subquery for callers whose FTS is not the driving table.
pub(super) fn push_branch_filters(
    query: &mut QueryBuilder<'_, Sqlite>,
    parsed: &ParsedSearchQuery,
    cc_index_ready: bool,
    with_text: bool,
) {
    if with_text {
        let fts_match = build_fts_query(&parsed.text_terms, true);
        if !fts_match.is_empty() {
            query.push(" AND m.rowid IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ");
            query.push_bind(fts_match);
            query.push(")");
        }
    }

    for constraint in &parsed.constraints {
        // A NULL operand must not drop a message the user excluded.
        query.push(if constraint.negated {
            " AND NOT COALESCE(("
        } else {
            " AND ("
        });
        push_pred(query, &constraint.pred, cc_index_ready);
        query.push(if constraint.negated { "), 0)" } else { ")" });
    }

    let exclusion = build_fts_exclusion(&parsed.excluded_terms);
    if !exclusion.is_empty() {
        // Subquery instead of FTS NOT syntax: it works identically for the
        // ranked and the operator-only branch.
        query.push(" AND m.rowid NOT IN (SELECT rowid FROM messages_fts WHERE messages_fts MATCH ");
        query.push_bind(exclusion);
        query.push(")");
    }
}

/// Whether the parsed query uses the cc index (so the caller can check that
/// its backfill is through).
pub(super) fn uses_cc(parsed: &ParsedSearchQuery) -> bool {
    parsed
        .constraints
        .iter()
        .any(|c| matches!(c.pred, Pred::Cc(_)))
}

// ---------------------------------------------------------------------------
// Provider search
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RemoteDialect {
    Gmail,
    Graph,
}

/// The account a provider query is built for: `account:` is decided here,
/// before any request, and workflow terms only reach Gmail when its labels
/// are authoritative.
pub struct RemoteAccount<'a> {
    pub email: &'a str,
    pub display_name: &'a str,
    pub label: Option<&'a str>,
    /// Satchel's own Done/Snoozed labels hold this account's workflow state.
    pub workflow_labels: bool,
}

impl RemoteAccount<'_> {
    fn matches(&self, value: &str) -> bool {
        [Some(self.email), Some(self.display_name), self.label]
            .into_iter()
            .flatten()
            .any(|name| name.to_lowercase().contains(value))
    }
}

/// One request to a provider.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemoteRequest {
    /// Provider query text; empty when only labels select.
    pub query: String,
    /// Gmail label names a hit must carry (`messages.list` `labelIds`).
    pub labels: Vec<&'static str>,
    /// Gmail label names a hit must not carry.
    pub excluded_labels: Vec<&'static str>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RemoteSearch {
    /// Hits are the union; empty when nothing may be sent.
    pub requests: Vec<RemoteRequest>,
    /// Operators this provider cannot check (`is:read`). Alternatives using
    /// one are left to the local search.
    pub unsupported: Vec<String>,
}

/// What to ask one account's provider. Alternatives that name another
/// account, or use a condition the provider cannot check, are dropped: a
/// looser query would return mail the local filter never saw.
pub fn plan_remote_search(
    raw: &str,
    dialect: RemoteDialect,
    account: &RemoteAccount<'_>,
) -> RemoteSearch {
    let expansion = super::search_expr::expand_search_query(raw);
    // A dropped group or fallback may have lost a condition (`-account:work`),
    // so nothing is sent rather than a wider query.
    if !expansion.warnings.is_empty() {
        return RemoteSearch::default();
    }
    let mut plan = RemoteSearch::default();
    // Alternatives without a label condition share one `OR` query.
    let mut plain: Vec<Vec<String>> = Vec::new();
    for branch in expansion.branches {
        let parsed = parse_search_query(&branch);
        if !parsed.warnings.is_empty() {
            return RemoteSearch::default();
        }
        if parsed
            .constraints
            .iter()
            .any(|c| matches!(&c.pred, Pred::Account(value) if account.matches(value) == c.negated))
        {
            continue;
        }
        let mut request = RemoteRequest::default();
        let mut atoms: Vec<String> = Vec::new();
        let mut positive = false;
        let mut checkable = true;
        for constraint in &parsed.constraints {
            if matches!(constraint.pred, Pred::Account(_)) {
                continue;
            }
            if let Some(label) = workflow_label(&constraint.pred, dialect, account) {
                positive = true;
                if constraint.negated {
                    request.excluded_labels.push(label);
                } else {
                    request.labels.push(label);
                }
            } else if let Some(atom) = render_remote(&constraint.pred, dialect) {
                positive = true;
                atoms.push(negate_remote(atom, constraint.negated, dialect));
            } else {
                checkable = false;
                if let Some(operator) = operator_name(&constraint.pred) {
                    if !plan.unsupported.contains(&operator) {
                        plan.unsupported.push(operator);
                    }
                }
            }
        }
        if !checkable {
            continue;
        }
        for term in &parsed.text_terms {
            if term.chars().any(char::is_alphanumeric) {
                positive = true;
                atoms.push(term.clone());
            }
        }
        for term in &parsed.excluded_terms {
            if term.chars().any(char::is_alphanumeric) {
                atoms.push(negate_remote(term.clone(), true, dialect));
            }
        }
        // Only exclusions would ask the provider for all of its mail.
        if !positive {
            continue;
        }
        if request.labels.is_empty() && request.excluded_labels.is_empty() {
            plain.push(atoms);
        } else {
            request.query = atoms.join(" ");
            plan.requests.push(request);
        }
    }
    let query = match plain.as_slice() {
        [] => return plan,
        [atoms] => atoms.join(" "),
        _ => plain
            .iter()
            .map(|atoms| format!("({})", atoms.join(" ")))
            .collect::<Vec<_>>()
            .join(" OR "),
    };
    plan.requests.insert(
        0,
        RemoteRequest {
            query,
            ..Default::default()
        },
    );
    plan
}

/// Satchel's Done/Snoozed label for a workflow condition. Selected by label id,
/// because Google does not document how `q` spells a nested label.
fn workflow_label(
    pred: &Pred,
    dialect: RemoteDialect,
    account: &RemoteAccount<'_>,
) -> Option<&'static str> {
    if dialect != RemoteDialect::Gmail || !account.workflow_labels {
        return None;
    }
    let (Pred::In(state) | Pred::State(state)) = pred else {
        return None;
    };
    match state.as_str() {
        "done" => Some(GMAIL_LABEL_DONE),
        "snoozed" => Some(GMAIL_LABEL_SNOOZED),
        _ => None,
    }
}

/// How the user wrote a condition a provider may not support.
fn operator_name(pred: &Pred) -> Option<String> {
    Some(match pred {
        Pred::Unread => "is:unread".into(),
        Pred::Read => "is:read".into(),
        Pred::Starred => "is:starred".into(),
        Pred::State(state) => format!("is:{state}"),
        Pred::In(state) => format!("in:{state}"),
        Pred::List(_) => "list:".into(),
        Pred::Before(_) => "before:".into(),
        Pred::After(_) => "after:".into(),
        _ => return None,
    })
}

fn negate_remote(atom: String, negated: bool, dialect: RemoteDialect) -> String {
    match (negated, dialect) {
        (false, _) => atom,
        (true, RemoteDialect::Gmail) => format!("-{atom}"),
        (true, RemoteDialect::Graph) => format!("NOT {atom}"),
    }
}

fn quoted(value: &str) -> String {
    let value = value.replace('"', "");
    if value.chars().any(char::is_whitespace) {
        format!("\"{value}\"")
    } else {
        value
    }
}

fn render_remote(pred: &Pred, dialect: RemoteDialect) -> Option<String> {
    // Gmail takes exact seconds; Graph only whole days, so a bound with a
    // time of day cannot be stated there.
    let secs = |date: &str| {
        chrono::DateTime::parse_from_rfc3339(date)
            .ok()
            .map(|dt| dt.timestamp())
    };
    let day = |date: &str| {
        let dt = chrono::DateTime::parse_from_rfc3339(date).ok()?;
        (dt.time() == chrono::NaiveTime::MIN).then(|| dt.format("%Y-%m-%d").to_string())
    };
    match dialect {
        RemoteDialect::Gmail => match pred {
            Pred::From(v) => Some(format!("from:{}", quoted(v))),
            Pred::To(v) => Some(format!("to:{}", quoted(v))),
            Pred::Cc(v) => Some(format!("cc:{}", quoted(v))),
            Pred::Subject(v) => Some(format!("subject:{}", quoted(v))),
            Pred::In(state) => match state.as_str() {
                "inbox" | "sent" | "drafts" | "trash" | "spam" => Some(format!("in:{state}")),
                _ => None,
            },
            // `workflow_label` covers the states Satchel's labels hold.
            Pred::State(_) => None,
            Pred::HasAttachment => Some("has:attachment".into()),
            Pred::Unread => Some("is:unread".into()),
            Pred::Read => Some("is:read".into()),
            Pred::Starred => Some("is:starred".into()),
            Pred::Before(date) => secs(date).map(|t| format!("before:{t}")),
            Pred::After(date) => secs(date).map(|t| format!("after:{t}")),
            Pred::Filename(v) => Some(format!("filename:{}", quoted(v))),
            Pred::List(v) => Some(format!("list:{}", quoted(v))),
            Pred::Larger(bytes) => Some(format!("larger:{bytes}")),
            Pred::Smaller(bytes) => Some(format!("smaller:{bytes}")),
            Pred::Account(_) | Pred::AccountIds(_) => None,
        },
        RemoteDialect::Graph => match pred {
            Pred::From(v) => Some(format!("from:{}", quoted(v))),
            Pred::To(v) => Some(format!("to:{}", quoted(v))),
            Pred::Cc(v) => Some(format!("cc:{}", quoted(v))),
            Pred::Subject(v) => Some(format!("subject:{}", quoted(v))),
            Pred::HasAttachment => Some("hasattachments:true".into()),
            Pred::Filename(v) => Some(format!("attachment:{}", quoted(v))),
            Pred::Larger(bytes) => Some(format!("size>{bytes}")),
            Pred::Smaller(bytes) => Some(format!("size<{bytes}")),
            Pred::After(date) => day(date).map(|d| format!("received>={d}")),
            Pred::Before(date) => day(date).map(|d| format!("received<{d}")),
            // KQL has no spelling for read state, workflow or list ids.
            _ => None,
        },
    }
}

/// Turns `account:` values into account ids. Matching happens here, in Rust, so
/// that case folding is Unicode-aware (`BÜRO`); SQLite `lower()` is ASCII-only.
pub(super) async fn resolve_accounts(
    pool: &sqlx::SqlitePool,
    branches: &mut [ParsedSearchQuery],
) -> Result<(), sqlx::Error> {
    let wanted = |b: &ParsedSearchQuery| {
        b.constraints
            .iter()
            .any(|c| matches!(c.pred, Pred::Account(_)))
    };
    if !branches.iter().any(wanted) {
        return Ok(());
    }
    let accounts: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as("SELECT id, email, display_name, label FROM accounts")
            .fetch_all(pool)
            .await?;
    for branch in branches {
        for constraint in &mut branch.constraints {
            if let Pred::Account(value) = &constraint.pred {
                let ids = accounts
                    .iter()
                    .filter(|(_, email, name, label)| {
                        RemoteAccount {
                            email,
                            display_name: name,
                            label: label.as_deref(),
                            workflow_labels: false,
                        }
                        .matches(value)
                    })
                    .map(|(id, ..)| id.clone())
                    .collect();
                constraint.pred = Pred::AccountIds(ids);
            }
        }
    }
    Ok(())
}
