//! Tier-2 SQL completion: pure context detection and suggestion ranking.
//!
//! The caller supplies the statement text, the caret (UTF-8 byte offset),
//! the active database's table catalog, and column lists for the tables the
//! statement references. Everything here is testable without a database.

/// The kind of suggestion, mirrored by the FFI record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionKind {
    Keyword,
    Table,
    Column,
}

/// One ranked suggestion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionItem {
    pub kind: CompletionKind,
    pub label: String,
    pub detail: String,
}

/// Columns for one referenced table, resolved by the engine through its
/// schema cache before suggestions are computed. The alias mirrors the
/// statement's FROM/JOIN clause so dot completion can resolve qualifiers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReferencedTableColumns {
    pub table: String,
    pub alias: Option<String>,
    pub columns: Vec<(String, String)>,
}

/// Common statement keywords offered as a fallback. Kept deliberately small:
/// the value of completion is schema names, not an SQL dictionary. Statement
/// openers are included because the console runs writes and DDL on
/// read-write profiles, not only reads.
pub const KEYWORDS: [&str; 51] = [
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "BETWEEN",
    "ORDER BY",
    "GROUP BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "OUTER JOIN",
    "ON",
    "AS",
    "DISTINCT",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION ALL",
    "EXISTS",
    "WITH",
    "SHOW",
    "DESCRIBE",
    "EXPLAIN",
    "ANALYZE",
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "ALTER",
    "CREATE",
    "DROP",
    "TRUNCATE",
    "CALL",
    "SET",
];

/// One lexical token. Backtick-quoted identifiers keep their interior dots
/// and case.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Token {
    text: String,
    quoted: bool,
}

fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

/// Tokenizes `text` into identifier words, quoted identifiers, numbers,
/// operators, and punctuation. Whitespace and comments are skipped.
fn tokenize(text: &str) -> Vec<Token> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < text.len() {
        let c = text[index..].chars().next().unwrap_or('\0');
        if c.is_whitespace() {
            index += c.len_utf8();
            continue;
        }
        // Comments are lexically irrelevant for completion. Advance by whole
        // chars: byte-wise stepping would land on a UTF-8 continuation byte
        // and panic the `text[index..]` slice on multibyte content.
        if c == '-' && bytes.get(index + 1) == Some(&b'-') {
            while let Some(next) = text[index..].chars().next() {
                if next == '\n' {
                    break;
                }
                index += next.len_utf8();
            }
            continue;
        }
        if c == '#' {
            while let Some(next) = text[index..].chars().next() {
                if next == '\n' {
                    break;
                }
                index += next.len_utf8();
            }
            continue;
        }
        if c == '/' && bytes.get(index + 1) == Some(&b'*') {
            match text[index + 2..].find("*/") {
                Some(end) => index += 2 + end + 2,
                None => index = text.len(),
            }
            continue;
        }
        let start = index;
        if c == '`' {
            index += 1;
            while let Some(next) = text[index..].chars().next() {
                index += next.len_utf8();
                if next == '`' {
                    break;
                }
            }
            let raw = &text[start.min(text.len())..index.min(text.len())];
            tokens.push(Token {
                text: raw.trim_matches('`').to_owned(),
                quoted: true,
            });
            continue;
        }
        if is_identifier_char(c) {
            while index < text.len() {
                let next = text[index..].chars().next().unwrap_or('\0');
                if !is_identifier_char(next) {
                    break;
                }
                index += next.len_utf8();
            }
            tokens.push(Token {
                text: text[start..index].to_owned(),
                quoted: false,
            });
            continue;
        }
        if c == '.' {
            index += 1;
            tokens.push(Token {
                text: ".".to_owned(),
                quoted: false,
            });
            continue;
        }
        index += c.len_utf8();
        tokens.push(Token {
            text: c.to_string(),
            quoted: false,
        });
    }
    tokens
}

/// Words that may follow a table name in FROM/JOIN without being its alias.
const NON_ALIAS_KEYWORDS: [&str; 18] = [
    "where", "join", "on", "group", "order", "limit", "having", "left", "right", "inner", "outer",
    "cross", "as", "union", "set", "values", "into", "using",
];

/// One `FROM`/`JOIN` reference: the table name plus its optional alias.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableReference {
    pub table: String,
    pub alias: Option<String>,
}

/// Extracts at most `bound` table references from the statement text so the
/// engine can resolve their columns lazily and boundedly.
#[must_use]
pub fn referenced_tables(text: &str, bound: usize) -> Vec<TableReference> {
    let tokens = tokenize(text);
    let mut references = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() && references.len() < bound {
        if tokens[index].quoted || !opens_table_reference(&tokens, index) {
            index += 1;
            continue;
        }
        let Some(table_token) = tokens.get(index + 1) else {
            break;
        };
        if table_token.text == "." || (!table_token.quoted && is_keyword(&table_token.text)) {
            index += 1;
            continue;
        }
        // Qualified names keep only the table component: consume
        // identifier (. identifier)* after FROM/JOIN.
        let mut parts = vec![table_token.text.clone()];
        let mut cursor = index + 2;
        while tokens.get(cursor).map(|t| t.text.as_str()) == Some(".")
            && tokens.get(cursor + 1).is_some_and(|t| {
                !t.quoted && !is_keyword(&t.text) && t.text != "." && t.text != ","
            })
        {
            parts.push(tokens[cursor + 1].text.clone());
            cursor += 2;
        }
        let table = parts.last().cloned().unwrap_or_default();
        let mut alias = None;
        if let Some(next) = tokens.get(cursor) {
            let next_lowered = next.text.to_ascii_lowercase();
            if next_lowered == "as" {
                if let Some(after) = tokens.get(cursor + 1) {
                    alias = Some(after.text.clone());
                    cursor += 2;
                }
            } else if !is_keyword(&next.text) && next.text != "," && next.text != "." {
                alias = Some(next.text.clone());
                cursor += 1;
            }
        }
        if !references
            .iter()
            .any(|r: &TableReference| r.table == table && r.alias == alias)
        {
            references.push(TableReference { table, alias });
        }
        index = cursor;
    }
    references
}

/// Whether the token at `index` introduces a table name. FROM and JOIN always
/// do. UPDATE and INTO do only as statement targets, so `ON DUPLICATE KEY
/// UPDATE`, `FOR UPDATE`, and `SELECT ... INTO @var` never register a fake
/// table that would hide the browsed table's columns.
fn opens_table_reference(tokens: &[Token], index: usize) -> bool {
    let previous = index
        .checked_sub(1)
        .map(|position| tokens[position].text.to_ascii_lowercase());
    match tokens[index].text.to_ascii_lowercase().as_str() {
        "from" | "join" => true,
        "update" => !matches!(previous.as_deref(), Some("key" | "for")),
        "into" => tokens.get(index + 1).is_some_and(|next| {
            is_table_name_token(next)
                && !matches!(
                    next.text.to_ascii_lowercase().as_str(),
                    "outfile" | "dumpfile"
                )
        }),
        _ => false,
    }
}

/// Identifiers and backtick-quoted names. Punctuation such as `@` or `(` can
/// never name a table.
fn is_table_name_token(token: &Token) -> bool {
    token.quoted
        || token
            .text
            .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

fn is_keyword(word: &str) -> bool {
    let lowered = word.to_ascii_lowercase();
    KEYWORDS.iter().any(|k| k.to_ascii_lowercase() == lowered)
        || NON_ALIAS_KEYWORDS.contains(&lowered.as_str())
}

/// Computes suggestions for `caret` (UTF-8 byte offset, clamped to a char
/// boundary) inside `text`.
///
/// Contexts:
/// - ends with `x.`: columns of the table or alias `x`
/// - last keyword is FROM/JOIN: table names
/// - otherwise: referenced-table columns plus keywords
///
/// Suppressed positions (empty result, no error):
/// - inside a string literal (`'…'` or `"…"`) or a comment (`--`, `#`,
///   `/* … */`). Like DataGrip/DBeaver/TablePlus, the popup stays out of
///   the way while writing literal text. Backticks do NOT suppress:
///   `` `aud `` is a mid-identifier qualifier, not a string.
#[must_use]
pub fn complete(
    text: &str,
    caret: usize,
    table_names: &[String],
    referenced: &[ReferencedTableColumns],
) -> Vec<CompletionItem> {
    complete_with_active_table(text, caret, table_names, referenced, None)
}

/// [`complete`] plus the table the user is browsing. That table's columns are
/// offered only while the statement names no table yet, so a half-written
/// `SELECT` previews it without overriding a FROM, JOIN, or UPDATE target. It
/// also resolves qualified references (`users.`) and leads FROM/JOIN table
/// suggestions.
#[must_use]
pub fn complete_with_active_table(
    text: &str,
    caret: usize,
    table_names: &[String],
    referenced: &[ReferencedTableColumns],
    active: Option<&ReferencedTableColumns>,
) -> Vec<CompletionItem> {
    let caret = clamp_caret(text, caret);
    let before = &text[..caret];
    if in_string_or_comment(before) {
        return Vec::new();
    }
    let prefix = current_prefix(before);

    // Dot completion applies when a qualifier dot sits immediately before
    // the caret or before the partial word being typed.
    let head = &before[..before.len() - prefix.len()];
    if let Some(qualifier) = dot_qualifier(head) {
        return dot_completion(&qualifier, referenced, active, &prefix);
    }

    let last_keyword = tokenize(before)
        .iter()
        .rev()
        .find(|token| !token.quoted && is_keyword(&token.text))
        .map(|token| token.text.to_ascii_lowercase());

    if last_keyword.is_some_and(|keyword| keyword == "from" || keyword == "join") {
        return suggest_tables(
            table_names,
            active.map(|table| table.table.as_str()),
            &prefix,
        );
    }
    let scope: &[ReferencedTableColumns] = match (referenced.is_empty(), active) {
        (true, Some(table)) => std::slice::from_ref(table),
        _ => referenced,
    };
    let mut items = suggest_columns(scope, None, &prefix);
    items.extend(suggest_keywords(&prefix));
    items
}

fn clamp_caret(text: &str, caret: usize) -> usize {
    let mut caret = caret.min(text.len());
    while caret > 0 && !text.is_char_boundary(caret) {
        caret -= 1;
    }
    caret
}

/// Reports whether `before` (the statement text up to the caret) ends inside
/// a string literal or a comment, where suggestions would only get in the
/// way of literal text. Backslash and doubled-quote escapes are honored so
/// `'it''s |'` still counts as inside; backticks never suppress because a
/// half-typed `` `aud `` is identifier input, not a string.
fn in_string_or_comment(before: &str) -> bool {
    enum State {
        Code,
        SingleQuote,
        DoubleQuote,
        LineComment,
        BlockComment,
    }
    let mut state = State::Code;
    let mut chars = before.chars().peekable();
    while let Some(c) = chars.next() {
        match state {
            State::Code => match c {
                '\'' => state = State::SingleQuote,
                '"' => state = State::DoubleQuote,
                '#' => state = State::LineComment,
                '-' if chars.peek() == Some(&'-') => {
                    chars.next();
                    state = State::LineComment;
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    state = State::BlockComment;
                }
                _ => {}
            },
            State::SingleQuote => match c {
                '\\' => {
                    chars.next();
                }
                '\'' if chars.peek() == Some(&'\'') => {
                    chars.next();
                }
                '\'' => state = State::Code,
                _ => {}
            },
            State::DoubleQuote => match c {
                '\\' => {
                    chars.next();
                }
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                }
                '"' => state = State::Code,
                _ => {}
            },
            State::LineComment => {
                if c == '\n' {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    state = State::Code;
                }
            }
        }
    }
    !matches!(state, State::Code)
}

/// The partial identifier immediately before the caret, if any.
fn current_prefix(before: &str) -> String {
    before
        .chars()
        .rev()
        .take_while(|c| is_identifier_char(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

/// Resolves the identifier (or backtick-quoted name) ending just before a
/// trailing dot, returning `None` when `head` does not end in a qualified
/// position or the qualifier is absent.
fn dot_qualifier(head: &str) -> Option<String> {
    let without_dot = head.strip_suffix('.')?;
    if let Some(name) = without_dot.strip_suffix('`') {
        let start = name.rfind('`')?;
        return Some(name[start + 1..].to_owned());
    }
    let name: String = without_dot
        .chars()
        .rev()
        .take_while(|c| is_identifier_char(*c))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (!name.is_empty()).then_some(name)
}

fn dot_completion(
    qualifier: &str,
    referenced: &[ReferencedTableColumns],
    active: Option<&ReferencedTableColumns>,
    prefix: &str,
) -> Vec<CompletionItem> {
    // An alias resolves to its table, a bare referenced name resolves directly,
    // and the browsed table is the last resort so `users.` works before a FROM.
    let entry = referenced
        .iter()
        .find(|r| r.alias.as_deref() == Some(qualifier))
        .or_else(|| {
            referenced
                .iter()
                .find(|r| r.table.eq_ignore_ascii_case(qualifier))
        })
        .or_else(|| active.filter(|table| table.table.eq_ignore_ascii_case(qualifier)));
    let Some(entry) = entry else {
        return Vec::new();
    };
    suggest_columns(std::slice::from_ref(entry), None, prefix)
}

/// Table names matching `prefix`, with `preferred` (the browsed table) first.
/// The partition is stable, so the rest keep catalog order.
fn suggest_tables(
    table_names: &[String],
    preferred: Option<&str>,
    prefix: &str,
) -> Vec<CompletionItem> {
    let items = table_names
        .iter()
        .filter(|name| prefix_matches(prefix, name))
        .map(|name| CompletionItem {
            kind: CompletionKind::Table,
            label: name.clone(),
            detail: "table".to_owned(),
        });
    let (mut leading, rest): (Vec<CompletionItem>, Vec<CompletionItem>) =
        items.partition(|item| preferred.is_some_and(|name| item.label.eq_ignore_ascii_case(name)));
    leading.extend(rest);
    leading
}

fn suggest_columns(
    referenced: &[ReferencedTableColumns],
    only_table: Option<&str>,
    prefix: &str,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    for entry in referenced {
        if let Some(table) = only_table {
            if entry.table != table {
                continue;
            }
        }
        for (column, data_type) in &entry.columns {
            if prefix_matches(prefix, column)
                && !items
                    .iter()
                    .any(|item: &CompletionItem| &item.label == column)
            {
                items.push(CompletionItem {
                    kind: CompletionKind::Column,
                    label: column.clone(),
                    detail: data_type.clone(),
                });
            }
        }
    }
    items
}

fn suggest_keywords(prefix: &str) -> Vec<CompletionItem> {
    KEYWORDS
        .iter()
        .filter(|keyword| prefix_matches(prefix, keyword))
        .map(|keyword| CompletionItem {
            kind: CompletionKind::Keyword,
            label: (*keyword).to_owned(),
            detail: "keyword".to_owned(),
        })
        .collect()
}

fn prefix_matches(prefix: &str, candidate: &str) -> bool {
    prefix.is_empty()
        || candidate
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(name, kind)| ((*name).to_owned(), (*kind).to_owned()))
            .collect()
    }

    fn referenced() -> Vec<ReferencedTableColumns> {
        vec![
            ReferencedTableColumns {
                table: "users".to_owned(),
                alias: Some("u".to_owned()),
                columns: columns(&[
                    ("id", "bigint"),
                    ("email", "varchar"),
                    ("created_at", "datetime"),
                ]),
            },
            ReferencedTableColumns {
                table: "orders".to_owned(),
                alias: Some("o".to_owned()),
                columns: columns(&[
                    ("id", "bigint"),
                    ("user_id", "bigint"),
                    ("total", "decimal"),
                ]),
            },
        ]
    }

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn empty_text_suggests_keywords() {
        let items = complete("", 0, &[], &[]);
        assert!(!items.is_empty());
        assert!(items
            .iter()
            .all(|item| item.kind == CompletionKind::Keyword));
    }

    #[test]
    fn caret_after_from_suggests_tables() {
        let tables = vec![
            "users".to_owned(),
            "orders".to_owned(),
            "audit_log".to_owned(),
        ];
        let items = complete("SELECT * FROM ", 14, &tables, &referenced());
        assert_eq!(labels(&items), vec!["users", "orders", "audit_log"]);
        assert!(items.iter().all(|item| item.kind == CompletionKind::Table));
    }

    #[test]
    fn caret_after_join_suggests_tables_with_prefix_filter() {
        let tables = vec![
            "users".to_owned(),
            "user_roles".to_owned(),
            "orders".to_owned(),
        ];
        let text = "SELECT * FROM users u JOIN us";
        let items = complete(text, text.len(), &tables, &referenced());
        assert_eq!(labels(&items), vec!["users", "user_roles"]);
    }

    #[test]
    fn select_list_suggests_referenced_columns_and_keywords() {
        let text = "SELECT  FROM users u";
        let caret = 7;
        let items = complete(text, caret, &[], &referenced());
        assert!(items.iter().any(|item| item.label == "email"));
        assert!(items.iter().any(|item| item.label == "total"));
        assert!(items
            .iter()
            .any(|item| item.kind == CompletionKind::Column && item.label == "created_at"));
        assert!(items.iter().any(|item| item.label == "WHERE"));
    }

    #[test]
    fn where_position_suggests_columns_only_plus_keywords() {
        let text = "SELECT * FROM users u WHERE ";
        let items = complete(text, text.len(), &["users".to_owned()], &referenced());
        assert!(items.iter().all(|item| item.kind != CompletionKind::Table));
        assert!(items.iter().any(|item| item.label == "id"));
    }

    #[test]
    fn alias_dot_resolves_to_that_tables_columns() {
        let text = "SELECT u. FROM users u JOIN orders o ON o.user_id = u.id";
        let caret = 9;
        let items = complete(text, caret, &[], &referenced());
        let column_labels: Vec<_> = items
            .iter()
            .filter(|item| item.kind == CompletionKind::Column)
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(column_labels, vec!["id", "email", "created_at"]);
        assert!(items.iter().all(|item| item.kind == CompletionKind::Column));
    }

    #[test]
    fn table_name_dot_resolves_directly_without_alias() {
        let text = "SELECT orders. FROM orders";
        let caret = 14;
        let items = complete(text, caret, &["orders".to_owned()], &referenced());
        let column_labels: Vec<_> = items
            .iter()
            .filter(|item| item.kind == CompletionKind::Column)
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(column_labels, vec!["id", "user_id", "total"]);
    }

    #[test]
    fn unknown_qualifier_yields_no_suggestions() {
        let text = "SELECT missing. FROM users u";
        let items = complete(text, 14, &[], &referenced());
        assert!(items.is_empty());
    }

    fn browsed_orders() -> ReferencedTableColumns {
        ReferencedTableColumns {
            table: "orders".to_owned(),
            alias: None,
            columns: columns(&[("id", "bigint"), ("status", "varchar")]),
        }
    }

    fn column_labels(items: &[CompletionItem]) -> Vec<&str> {
        items
            .iter()
            .filter(|item| item.kind == CompletionKind::Column)
            .map(|item| item.label.as_str())
            .collect()
    }

    #[test]
    fn browsed_table_columns_preview_while_statement_names_no_table() {
        let text = "SELECT ";
        let active = browsed_orders();
        let items = complete_with_active_table(text, text.len(), &[], &[], Some(&active));
        assert_eq!(column_labels(&items), vec!["id", "status"]);
        assert!(items.iter().any(|item| item.label == "WHERE"));
    }

    #[test]
    fn browsed_table_columns_yield_to_statement_references() {
        let text = "SELECT  FROM users u";
        let active = browsed_orders();
        let items = complete_with_active_table(text, 7, &[], &referenced(), Some(&active));
        assert!(items.iter().all(|item| item.label != "status"));
        assert!(items.iter().any(|item| item.label == "email"));
    }

    #[test]
    fn browsed_table_qualifier_resolves_before_any_from() {
        let text = "SELECT orders.";
        let active = browsed_orders();
        let items = complete_with_active_table(text, text.len(), &[], &[], Some(&active));
        assert_eq!(column_labels(&items), vec!["id", "status"]);
    }

    #[test]
    fn from_lists_browsed_table_first_and_keeps_catalog_order_for_rest() {
        let tables = vec![
            "audit_log".to_owned(),
            "orders".to_owned(),
            "users".to_owned(),
        ];
        let active = ReferencedTableColumns {
            table: "users".to_owned(),
            alias: None,
            columns: columns(&[("id", "bigint")]),
        };
        let text = "SELECT * FROM ";
        let items = complete_with_active_table(text, text.len(), &tables, &[], Some(&active));
        assert_eq!(labels(&items), vec!["users", "audit_log", "orders"]);
    }

    #[test]
    fn complete_without_active_table_matches_plain_completion() {
        let text = "SELECT  FROM users u";
        let plain = complete(text, 7, &[], &referenced());
        let with_none = complete_with_active_table(text, 7, &[], &referenced(), None);
        assert_eq!(labels(&plain), labels(&with_none));
    }

    #[test]
    fn update_target_is_a_table_reference() {
        assert_eq!(
            referenced_tables("UPDATE users u SET u.email = 'x'", 8),
            table_refs(&[("users", Some("u"))])
        );
    }

    #[test]
    fn duplicate_key_update_and_for_update_are_not_table_references() {
        assert_eq!(
            referenced_tables(
                "INSERT INTO users SET id = 1 ON DUPLICATE KEY UPDATE id = id",
                8
            ),
            table_refs(&[("users", None)])
        );
        assert_eq!(
            referenced_tables("SELECT * FROM users WHERE id = 1 FOR UPDATE", 8),
            table_refs(&[("users", None)])
        );
    }

    #[test]
    fn select_into_variable_and_outfile_are_not_table_references() {
        assert_eq!(
            referenced_tables("SELECT id INTO @last_id FROM users", 8),
            table_refs(&[("users", None)])
        );
        assert_eq!(
            referenced_tables("SELECT * INTO OUTFILE '/tmp/x' FROM users", 8),
            table_refs(&[("users", None)])
        );
    }

    #[test]
    fn partial_word_after_alias_dot_filters_that_tables_columns() {
        let text = "SELECT u.em FROM users u";
        let items = complete(text, 10, &[], &referenced());
        assert_eq!(labels(&items), vec!["email"]);
    }

    #[test]
    fn backtick_quoted_prefix_filters_case_insensitively() {
        let tables = vec!["audit_log".to_owned()];
        let text = "SELECT * FROM `aud";
        let items = complete(text, text.len(), &tables, &[]);
        assert_eq!(labels(&items), vec!["audit_log"]);
    }

    #[test]
    fn prefix_filter_is_case_insensitive_for_columns() {
        let text = "SELECT em FROM users u";
        let items = complete(text, 9, &[], &referenced());
        assert_eq!(labels(&items), vec!["email"]);
    }

    #[test]
    fn comments_are_ignored_by_context_detection() {
        let tables = vec!["users".to_owned()];
        let text = "SELECT * -- note\n FROM ";
        let items = complete(text, text.len(), &tables, &[]);
        assert_eq!(labels(&items), vec!["users"]);
    }

    #[test]
    fn string_literal_semicolon_does_not_confuse_reference_scan() {
        let text = "SELECT * FROM users u WHERE u.email = 'a;b' AND u.";
        let items = complete(text, text.len(), &["users".to_owned()], &referenced());
        assert!(items
            .iter()
            .any(|item| item.kind == CompletionKind::Column && item.label == "email"));
    }

    #[test]
    fn caret_clamps_to_char_boundary() {
        let text = "SELECT é FROM users u WHERE ";
        // Caret lands mid-way through the two-byte 'é'.
        let items = complete(text, 9, &[], &referenced());
        assert!(!items.is_empty());
    }

    #[test]
    fn referenced_tables_extracts_tables_and_aliases() {
        let references = referenced_tables(
            "SELECT * FROM users AS u JOIN orders o ON o.user_id = u.id",
            8,
        );
        assert_eq!(
            references,
            vec![
                TableReference {
                    table: "users".to_owned(),
                    alias: Some("u".to_owned())
                },
                TableReference {
                    table: "orders".to_owned(),
                    alias: Some("o".to_owned())
                },
            ]
        );
    }

    #[test]
    fn referenced_tables_respects_bound_and_deduplicates() {
        let references = referenced_tables(
            "SELECT * FROM users JOIN users JOIN orders JOIN audit_log",
            2,
        );
        assert_eq!(references.len(), 2);
        assert_eq!(references[0].table, "users");
        assert_eq!(references[1].table, "orders");
    }

    #[test]
    fn referenced_tables_handles_qualified_names() {
        let references = referenced_tables("SELECT * FROM tenant.users u", 8);
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].table, "users");
        assert_eq!(references[0].alias.as_deref(), Some("u"));
    }

    #[test]
    fn multiple_referenced_tables_union_their_columns() {
        let text = "SELECT  FROM users u JOIN orders o ON o.user_id = u.id";
        let items = complete(text, 7, &[], &referenced());
        for expected in ["id", "email", "created_at", "total"] {
            assert!(
                items.iter().any(|item| item.label == expected),
                "missing column {expected}"
            );
        }
        // Duplicated column names across tables appear once.
        assert_eq!(items.iter().filter(|item| item.label == "id").count(), 1);
    }

    fn table_refs(entries: &[(&str, Option<&str>)]) -> Vec<TableReference> {
        entries
            .iter()
            .map(|(table, alias)| TableReference {
                table: (*table).to_owned(),
                alias: alias.map(str::to_owned),
            })
            .collect()
    }

    #[test]
    fn referenced_tables_covers_join_keyword_variants() {
        let references = referenced_tables(
            "SELECT * FROM users u \
             LEFT JOIN orders o ON o.user_id = u.id \
             RIGHT JOIN payments p ON p.order_id = o.id \
             INNER JOIN refunds r ON r.payment_id = p.id \
             CROSS JOIN ledger l",
            8,
        );
        assert_eq!(
            references,
            table_refs(&[
                ("users", Some("u")),
                ("orders", Some("o")),
                ("payments", Some("p")),
                ("refunds", Some("r")),
                ("ledger", Some("l")),
            ])
        );
    }

    #[test]
    fn referenced_tables_comma_join_captures_only_first_reference() {
        let references =
            referenced_tables("SELECT * FROM users u, orders o WHERE o.user_id = u.id", 8);
        assert_eq!(references, table_refs(&[("users", Some("u"))]));
    }

    #[test]
    fn referenced_tables_subquery_inner_from_is_picked_up() {
        let references = referenced_tables(
            "SELECT * FROM (SELECT id FROM users) t JOIN orders o ON o.id = t.id",
            8,
        );
        assert_eq!(
            references,
            table_refs(&[("(", None), ("users", Some(")")), ("orders", Some("o"))])
        );
    }

    #[test]
    fn referenced_tables_quoted_identifiers_preserve_verbatim_names() {
        let references = referenced_tables(
            "SELECT * FROM `Weird Table` AS t JOIN `orders` o ON o.user_id = t.id",
            8,
        );
        assert_eq!(
            references,
            table_refs(&[("Weird Table", Some("t")), ("orders", Some("o"))])
        );
    }

    #[test]
    fn referenced_tables_dotted_backtick_qualifier_degrades_to_qualifier_table() {
        let references = referenced_tables("SELECT * FROM `db`.`orders` o", 8);
        assert_eq!(references, table_refs(&[("db", None)]));
    }

    #[test]
    fn referenced_tables_lowercase_keywords_trigger_and_name_case_is_preserved() {
        let references = referenced_tables("select * from Users u order by ID", 4);
        assert_eq!(references, table_refs(&[("Users", Some("u"))]));
    }

    #[test]
    fn referenced_tables_degenerate_inputs_yield_nothing() {
        assert!(referenced_tables("SELECT * FROM", 8).is_empty());
        assert!(referenced_tables("SELECT * FROM users", 0).is_empty());
    }

    #[test]
    fn hash_and_unterminated_block_comments_are_skipped() {
        let references = referenced_tables("SELECT * # note\n FROM users", 8);
        assert_eq!(references, table_refs(&[("users", None)]));
        assert!(referenced_tables("/* unterminated FROM users", 8).is_empty());
    }

    #[test]
    fn keyword_suggestions_include_multi_word_forms() {
        let ord_text = "SELECT * FROM users u WHERE id ORD";
        let ord = complete(ord_text, ord_text.len(), &[], &[]);
        assert_eq!(labels(&ord), vec!["ORDER BY"]);
        assert!(ord.iter().all(|item| item.kind == CompletionKind::Keyword));

        let union_text = "SELECT id FROM users UNION";
        let union = complete(union_text, union_text.len(), &[], &[]);
        assert_eq!(labels(&union), vec!["UNION ALL"]);

        let left_text = "SELECT * FROM users u WHERE id LE";
        let left = complete(left_text, left_text.len(), &[], &[]);
        assert_eq!(labels(&left), vec!["LEFT JOIN"]);
    }

    #[test]
    fn columns_precede_keywords_and_details_are_stable() {
        let items = complete("SELECT ", 7, &[], &referenced());
        assert_eq!(
            labels(&items)[..5],
            ["id", "email", "created_at", "user_id", "total"]
        );
        assert!(items[..5]
            .iter()
            .all(|item| item.kind == CompletionKind::Column));
        assert!(items[5..]
            .iter()
            .all(|item| item.kind == CompletionKind::Keyword));
        assert_eq!(
            items.iter().find(|item| item.label == "total").unwrap(),
            &CompletionItem {
                kind: CompletionKind::Column,
                label: "total".to_owned(),
                detail: "decimal".to_owned(),
            }
        );
        assert!(items[5..].iter().all(|item| item.detail == "keyword"));
    }

    #[test]
    fn mid_token_caret_filters_by_partial_prefix() {
        let text = "SELECT totx FROM orders o";
        let items = complete(text, 10, &[], &referenced());
        assert_eq!(labels(&items), vec!["total"]);
    }

    #[test]
    fn dot_completion_after_backtick_quoted_qualifier() {
        let text = "SELECT `orders`. FROM orders";
        let items = complete(text, 16, &[], &referenced());
        assert_eq!(labels(&items), vec!["id", "user_id", "total"]);
    }

    #[test]
    fn from_context_with_empty_catalog_suggests_nothing() {
        let items = complete("SELECT * FROM ", 14, &[], &[]);
        assert!(items.is_empty());
    }

    #[test]
    fn caret_inside_single_quoted_string_suggests_nothing() {
        let text = "SELECT * FROM users u WHERE u.email = 'a";
        let items = complete(text, text.len(), &["users".to_owned()], &referenced());
        assert!(items.is_empty());
    }

    #[test]
    fn caret_inside_double_quoted_string_suggests_nothing() {
        let text = "SELECT \"partial";
        let items = complete(text, text.len(), &[], &referenced());
        assert!(items.is_empty());
    }

    #[test]
    fn closed_string_followed_by_code_suggests_again() {
        let text = "SELECT 'done' FROM users u WHERE ";
        let items = complete(text, text.len(), &["users".to_owned()], &referenced());
        assert!(items.iter().any(|item| item.label == "id"));
    }

    #[test]
    fn caret_inside_line_and_block_comments_suggests_nothing() {
        let dash = "SELECT 1 -- typing a no";
        assert!(complete(dash, dash.len(), &[], &referenced()).is_empty());
        let hash = "SELECT 1 # typing a no";
        assert!(complete(hash, hash.len(), &[], &referenced()).is_empty());
        let block = "SELECT 1 /* typing a no";
        assert!(complete(block, block.len(), &[], &referenced()).is_empty());
        let closed = "SELECT 1 /* done */ SELECT ";
        assert!(!complete(closed, closed.len(), &[], &referenced()).is_empty());
    }

    #[test]
    fn multibyte_text_in_dash_comment_does_not_panic() {
        // Each multibyte char previously advanced the scanner by one byte,
        // landing mid-char and slicing on a non-boundary.
        let text = "SELECT id -- café ünïcode 日本語\nFROM users u";
        let items = complete(text, text.len(), &["users".to_owned()], &[]);
        assert!(!items.is_empty());
        let references = referenced_tables(text, text.len());
        assert_eq!(references, table_refs(&[("users", Some("u"))]));
    }

    #[test]
    fn multibyte_text_in_hash_comment_and_backticks_does_not_panic() {
        let text = "SELECT `合計` # コメント\nFROM 注文 o";
        let items = complete(text, text.len(), &[], &[]);
        let _ = items;
        let references = referenced_tables("SELECT * FROM `表` t JOIN `注文` o", 8);
        assert_eq!(
            references,
            table_refs(&[("表", Some("t")), ("注文", Some("o"))])
        );
    }
}
