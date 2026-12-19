//! Conservative, opt-in SQL pretty-printer.
//!
//! This is a token formatter, not a parser. It uppercases bare SQL keywords,
//! puts major clauses on their own lines, and indents continuation clauses.
//! String literals, quoted identifiers and comments are copied byte-for-byte;
//! no expression is rewritten and no token is ever merged with its neighbour,
//! so formatting cannot change the meaning of the SQL. It is deterministic and
//! idempotent, and is only ever called from the explicit "Format" action.

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    Number,
    Operator,
    OpenParen,
    CloseParen,
    Comma,
    Semicolon,
    Dot,
    String,
    QuotedIdent,
    LineComment,
    BlockComment,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    text: String,
}

impl Token {
    fn new(kind: Kind, text: String) -> Self {
        Self { kind, text }
    }

    fn is_comment(&self) -> bool {
        matches!(self.kind, Kind::LineComment | Kind::BlockComment)
    }

    fn is_word(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(word)
    }
}

/// Indentation used for continuation clauses (`AND`, `OR`, `ON`).
const INDENT: &str = "    ";

/// Format SQL without changing its meaning. Never called automatically; the
/// console invokes this only from the explicit Format action. Invalid or empty
/// input is tolerated: every unrecognised byte stays part of some token and is
/// preserved verbatim.
pub fn format_sql(input: &str) -> String {
    let tokens = tokenize(input);
    render(&tokens)
}

/// Resolve the physical source of a plain, single-table SELECT for optional
/// plan context. Leave joins, CTEs and nested queries to the plan evidence.
pub(crate) fn single_select_source(sql: &str, database: &str) -> Option<(String, String)> {
    if sql.len() > 32 * 1024 {
        return None;
    }
    let tokens = tokenize(sql);
    if tokens.iter().any(|token| token.text.starts_with("/*!")) {
        return None;
    }
    let mut tokens: Vec<_> = tokens.iter().filter(|token| !token.is_comment()).collect();
    if tokens
        .last()
        .is_some_and(|token| token.kind == Kind::Semicolon)
    {
        tokens.pop();
    }
    let (start, rest) = tokens.split_first()?;
    if !start.is_word("SELECT")
        || rest.iter().any(|token| {
            token.kind == Kind::Semicolon
                || ["SELECT", "UNION", "INTERSECT", "EXCEPT"]
                    .iter()
                    .any(|word| token.is_word(word))
        })
    {
        return None;
    }
    let mut depth = 0usize;
    let from = rest.iter().position(|token| {
        match token.kind {
            Kind::OpenParen => depth += 1,
            Kind::CloseParen => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && token.is_word("FROM")
    })?;
    let (first, tail) = rest[from + 1..].split_first()?;
    let identifier = |token: &Token| match token.kind {
        Kind::Word => Some(token.text.clone()),
        Kind::QuotedIdent => Some(
            token
                .text
                .strip_prefix('`')?
                .strip_suffix('`')?
                .replace("``", "`"),
        ),
        _ => None,
    };
    let first = identifier(first)?;
    let (schema, table, tail) = match tail {
        [dot, name, tail @ ..] if dot.kind == Kind::Dot => (first, identifier(name)?, tail),
        tail => (database.to_owned(), first, tail),
    };
    let starts_clause = |token: &Token| {
        [
            "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "FOR", "WINDOW",
        ]
        .iter()
        .any(|word| token.is_word(word))
    };
    let tail = match tail {
        [as_token, alias, tail @ ..] if as_token.is_word("AS") => {
            identifier(alias)?;
            tail
        }
        [alias, tail @ ..] if !starts_clause(alias) => {
            identifier(alias)?;
            tail
        }
        tail => tail,
    };
    if tail.first().is_some_and(|token| !starts_clause(token)) {
        return None;
    }
    Some((schema, table))
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

fn is_operator_byte(c: u8) -> bool {
    matches!(
        c,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'<'
            | b'>'
            | b'='
            | b'!'
            | b'~'
            | b'^'
            | b'&'
            | b'|'
            | b'?'
            | b':'
    )
}

fn is_comment_space(c: u8) -> bool {
    c.is_ascii_whitespace() || c.is_ascii_control()
}

/// Scan a quoted region starting at `quote`, honouring doubled quotes and, for
/// string quotes, MySQL backslash escapes. An unterminated region consumes the
/// remaining bytes so they are preserved verbatim.
fn scan_quoted(bytes: &[u8], start: usize, quote: u8, backslash_escapes: bool) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let c = bytes[i];
        if c == quote {
            if i + 1 < bytes.len() && bytes[i + 1] == quote {
                i += 2;
                continue;
            }
            return i + 1;
        }
        if backslash_escapes && c == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        i += 1;
    }
    bytes.len()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    if bytes[i] == b'0' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'x' | b'X') {
        i += 2;
        while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
            i += 1;
        }
        return i;
    }
    if bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut end = i + 1;
        if end < bytes.len() && matches!(bytes[end], b'+' | b'-') {
            end += 1;
        }
        if end < bytes.len() && bytes[end].is_ascii_digit() {
            i = end;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    i
}

fn tokenize(input: &str) -> Vec<Token> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            tokens.push(Token::new(Kind::LineComment, input[start..i].to_owned()));
            continue;
        }
        if c == b'-'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'-'
            && (i + 2 == bytes.len() || is_comment_space(bytes[i + 2]))
        {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            tokens.push(Token::new(Kind::LineComment, input[start..i].to_owned()));
            continue;
        }
        if c == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            tokens.push(Token::new(Kind::BlockComment, input[start..i].to_owned()));
            continue;
        }
        if c == b'\'' || c == b'"' {
            let start = i;
            i = scan_quoted(bytes, i, c, true);
            tokens.push(Token::new(Kind::String, input[start..i].to_owned()));
            continue;
        }
        if c == b'`' {
            let start = i;
            i = scan_quoted(bytes, i, b'`', false);
            tokens.push(Token::new(Kind::QuotedIdent, input[start..i].to_owned()));
            continue;
        }
        let kind = match c {
            b'(' => Some(Kind::OpenParen),
            b')' => Some(Kind::CloseParen),
            b',' => Some(Kind::Comma),
            b';' => Some(Kind::Semicolon),
            b'.' if !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => Some(Kind::Dot),
            _ => None,
        };
        if let Some(kind) = kind {
            i += 1;
            tokens.push(Token::new(kind, (c as char).to_string()));
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            i = scan_number(bytes, i);
            tokens.push(Token::new(Kind::Number, input[start..i].to_owned()));
            continue;
        }
        if is_word_byte(c) {
            let start = i;
            while i < bytes.len() && is_word_byte(bytes[i]) {
                i += 1;
            }
            tokens.push(Token::new(Kind::Word, input[start..i].to_owned()));
            continue;
        }
        if is_operator_byte(c) {
            let start = i;
            while i < bytes.len() && is_operator_byte(bytes[i]) {
                i += 1;
            }
            tokens.push(Token::new(Kind::Operator, input[start..i].to_owned()));
            continue;
        }
        // Defensive fallback: one byte, preserved as an operator-like token.
        let start = i;
        i += 1;
        tokens.push(Token::new(Kind::Operator, input[start..i].to_owned()));
    }
    tokens
}

/// Keywords whose bare spelling is uppercased. Function names are included:
/// SQL identifier/function matching is case-insensitive, so this is cosmetic
/// only. Quoted identifiers and literal contents are never touched.
fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "SELECT"
            | "FROM"
            | "WHERE"
            | "GROUP"
            | "BY"
            | "ORDER"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "OUTER"
            | "FULL"
            | "CROSS"
            | "NATURAL"
            | "STRAIGHT_JOIN"
            | "ON"
            | "USING"
            | "AS"
            | "AND"
            | "OR"
            | "XOR"
            | "NOT"
            | "IS"
            | "NULL"
            | "IN"
            | "LIKE"
            | "REGEXP"
            | "RLIKE"
            | "BETWEEN"
            | "EXISTS"
            | "UNION"
            | "ALL"
            | "DISTINCT"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "REPLACE"
            | "CREATE"
            | "TABLE"
            | "DROP"
            | "ALTER"
            | "INDEX"
            | "VIEW"
            | "DATABASE"
            | "SCHEMA"
            | "WITH"
            | "RECURSIVE"
            | "CASE"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "ASC"
            | "DESC"
            | "TRUE"
            | "FALSE"
            | "DEFAULT"
            | "CAST"
            | "CONVERT"
            | "INTERVAL"
            | "OVER"
            | "PARTITION"
            | "ROWS"
            | "RANGE"
            | "PRECEDING"
            | "FOLLOWING"
            | "CURRENT"
            | "ROW"
            | "UNBOUNDED"
            | "PRIMARY"
            | "KEY"
            | "FOREIGN"
            | "REFERENCES"
            | "UNIQUE"
            | "CHECK"
            | "CONSTRAINT"
            | "EXPLAIN"
            | "ANALYZE"
            | "SHOW"
            | "DESCRIBE"
            | "USE"
            | "RETURNING"
            | "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "COALESCE"
            | "IFNULL"
            | "NULLIF"
    )
}

#[derive(Clone, Copy)]
enum Clause {
    Major,
    Continuation,
}

fn next_word_is(tokens: &[Token], from: usize, word: &str) -> bool {
    tokens[from + 1..]
        .iter()
        .find(|token| !token.is_comment())
        .is_some_and(|token| token.is_word(word))
}

fn is_join_modifier(token: &Token) -> bool {
    token.kind == Kind::Word
        && matches!(
            token.text.to_ascii_uppercase().as_str(),
            "LEFT" | "RIGHT" | "INNER" | "OUTER" | "FULL" | "CROSS" | "NATURAL"
        )
}

fn joined_by(tokens: &[Token], from: usize) -> bool {
    tokens[from + 1..]
        .iter()
        .filter(|token| !token.is_comment())
        .take(2)
        .any(|token| token.is_word("JOIN"))
}

fn clause_at(tokens: &[Token], index: usize) -> Option<Clause> {
    let token = &tokens[index];
    if token.kind != Kind::Word {
        return None;
    }
    let upper = token.text.to_ascii_uppercase();
    match upper.as_str() {
        "SELECT" | "FROM" | "WHERE" | "HAVING" | "LIMIT" | "OFFSET" | "UNION" | "JOIN" => {
            Some(Clause::Major)
        }
        "GROUP" | "ORDER" if next_word_is(tokens, index, "BY") => Some(Clause::Major),
        "LEFT" | "RIGHT" | "INNER" | "OUTER" | "FULL" | "CROSS" | "NATURAL"
            if joined_by(tokens, index) =>
        {
            Some(Clause::Major)
        }
        "AND" | "OR" | "ON" => Some(Clause::Continuation),
        _ => None,
    }
}

fn token_text(token: &Token) -> String {
    if token.kind == Kind::Word {
        let upper = token.text.to_ascii_uppercase();
        if is_keyword(&upper) {
            return upper;
        }
    }
    token.text.clone()
}

fn needs_space(previous: Option<&Token>, current: &Token) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    if matches!(
        current.kind,
        Kind::CloseParen | Kind::Comma | Kind::Semicolon | Kind::Dot
    ) {
        return false;
    }
    if matches!(previous.kind, Kind::OpenParen | Kind::Dot) {
        return false;
    }
    if current.kind == Kind::OpenParen {
        return !matches!(
            previous.kind,
            Kind::Word | Kind::CloseParen | Kind::QuotedIdent | Kind::String
        );
    }
    true
}

fn render(tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut depth: i32 = 0;
    let mut line_indent = 0usize;

    for (index, token) in tokens.iter().enumerate() {
        let previous = index.checked_sub(1).map(|i| &tokens[i]);
        let mut newline = false;
        if index > 0 {
            if previous.is_some_and(|token| token.kind == Kind::LineComment)
                || (previous.is_some_and(|token| token.kind == Kind::Semicolon) && depth == 0)
            {
                newline = true;
            } else if depth == 0 {
                // `LEFT OUTER JOIN` is one clause: only its first word starts a
                // line, so a join word following another join word stays put.
                let continues_join = previous.is_some_and(is_join_modifier)
                    && (token.is_word("JOIN") || is_join_modifier(token));
                match clause_at(tokens, index) {
                    Some(Clause::Major) if !continues_join => {
                        newline = true;
                        line_indent = 0;
                    }
                    Some(Clause::Continuation) => {
                        newline = true;
                        line_indent = 1;
                    }
                    _ => {}
                }
            }
        }

        if newline {
            out.push('\n');
            for _ in 0..line_indent {
                out.push_str(INDENT);
            }
        } else if needs_space(previous, token) {
            out.push(' ');
        }

        out.push_str(&token_text(token));
        match token.kind {
            Kind::OpenParen => depth += 1,
            Kind::CloseParen => depth = (depth - 1).max(0),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_schema_source_resolves_only_unambiguous_single_table_selects() {
        assert_eq!(
            single_select_source(
                "SELECT EXTRACT(YEAR FROM created_at) FROM orders WHERE id = 1",
                "tenant"
            ),
            Some(("tenant".into(), "orders".into()))
        );
        assert_eq!(
            single_select_source(
                "SELECT o.id FROM `another schema`.`order``items` AS o;",
                "tenant"
            ),
            Some(("another schema".into(), "order`items".into()))
        );
        assert_eq!(
            single_select_source("SELECT o.id FROM orders o WHERE o.id = 1", "tenant"),
            Some(("tenant".into(), "orders".into()))
        );
        for sql in [
            "SELECT 'FROM orders'",
            "SELECT * FROM orders JOIN other USING (id)",
            "SELECT * FROM orders, other",
            "SELECT * FROM orders WHERE id IN (SELECT id FROM other)",
            "SELECT * FROM JSON_TABLE('[1]', '$[*]' COLUMNS (id INT PATH '$'))",
            "WITH orders AS (SELECT * FROM other) SELECT * FROM orders",
            "SELECT * FROM orders /*!80000 JOIN other USING (id) */",
            "SELECT * FROM orders; SELECT * FROM other",
        ] {
            assert!(single_select_source(sql, "tenant").is_none(), "{sql}");
        }
    }

    fn fmt(sql: &str) -> String {
        format_sql(sql)
    }

    #[test]
    fn uppercases_keywords_but_not_identifiers_or_quoted_text() {
        let out = fmt("select customerId, count(*) from `Order` where active = true");
        assert_eq!(
            out,
            "SELECT customerId, COUNT(*)\nFROM `Order`\nWHERE active = TRUE"
        );
        assert!(
            out.contains("customerId"),
            "mixed-case identifier changed: {out}"
        );
        assert!(out.contains("`Order`"), "quoted identifier changed: {out}");
    }

    #[test]
    fn puts_major_clauses_on_their_own_lines() {
        let out = fmt("select id from users where id = 1 group by id order by id limit 10");
        assert_eq!(
            out,
            "SELECT id\nFROM users\nWHERE id = 1\nGROUP BY id\nORDER BY id\nLIMIT 10"
        );
    }

    #[test]
    fn handles_join_union_having_and_subclauses() {
        let out = fmt(
            "select a.id from a left join b on a.id = b.id where a.x = 1 and a.y = 2 having count(*) > 1 union select id from c",
        );
        assert_eq!(
            out,
            "SELECT a.id\nFROM a\nLEFT JOIN b\n    ON a.id = b.id\nWHERE a.x = 1\n    AND a.y = 2\nHAVING COUNT(*) > 1\nUNION\nSELECT id\nFROM c"
        );
    }

    #[test]
    fn preserves_string_literals_byte_for_byte() {
        let sql = "select 'select from where; -- not a comment' as s, \"MiXeD cAsE\" as d from t";
        let out = fmt(sql);
        assert!(
            out.contains("'select from where; -- not a comment'"),
            "{out}"
        );
        assert!(out.contains("\"MiXeD cAsE\""), "{out}");
    }

    #[test]
    fn preserves_line_block_and_hash_comments() {
        let sql = "select a -- select from where\nfrom t /* GROUP BY x */ where b = 1 # trailing select\nand c = 2";
        let out = fmt(sql);
        assert!(out.contains("-- select from where\n"), "{out}");
        assert!(out.contains("/* GROUP BY x */"), "{out}");
        assert!(out.contains("# trailing select\n"), "{out}");
    }

    #[test]
    fn does_not_break_multi_character_operators_or_wildcards() {
        let out = fmt("select * from t where a >= 1 and b <> 2 and c != 3 and d = 1e-3");
        assert!(out.contains("a >= 1"), "{out}");
        assert!(out.contains("b <> 2"), "{out}");
        assert!(out.contains("c != 3"), "{out}");
        assert!(out.contains("d = 1e-3"), "{out}");
        assert!(out.contains("SELECT *"), "{out}");
        assert!(out.contains("\nFROM t"), "{out}");
    }

    #[test]
    fn leaves_subqueries_and_nested_expressions_on_one_line() {
        let out = fmt("select id from t where id in (select id from u where x = 1) and y = 2");
        assert!(out.contains("IN(SELECT id FROM u WHERE x = 1)"), "{out}");
    }

    #[test]
    fn is_idempotent_on_representative_sql() {
        let samples = [
            "select a, b from t where x = 1 and y in (1, 2) order by a desc",
            "select 'it''s -- fine' as s /* c */ from `weird table` where a>=1",
            "insert into t (a,b) values (1,2); update t set a = 3 where b = 4;",
            "WITH x AS (SELECT 1 AS n) SELECT n FROM x WHERE n > 0",
            "select\n  a\nfrom t",
        ];
        for sample in samples {
            let once = fmt(sample);
            let twice = fmt(&once);
            assert_eq!(once, twice, "not idempotent for {sample:?}");
        }
    }

    #[test]
    fn empty_and_whitespace_input_is_safe() {
        assert_eq!(fmt(""), "");
        assert_eq!(fmt("   \n\t "), "");
    }

    #[test]
    fn invalid_input_is_preserved_without_panicking() {
        let unterminated = "select 'never closed from t where x = 1";
        assert_eq!(fmt(unterminated), "SELECT 'never closed from t where x = 1");
        let unbalanced = "select (a, b from t) where x = )";
        let out = fmt(unbalanced);
        assert!(out.contains("SELECT(a, b FROM t)"), "{out}");
    }

    #[test]
    fn formatting_is_a_pure_function_of_its_input() {
        let input = String::from("select a from t");
        let formatted = fmt(&input);
        assert_eq!(input, "select a from t", "formatter mutated its input");
        assert_ne!(formatted, input, "formatter did nothing");
    }
}
