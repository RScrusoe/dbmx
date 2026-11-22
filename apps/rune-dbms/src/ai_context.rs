//! Builds a compact, secret-free "copy prompt for AI" string from bounded
//! inputs. No file or database access happens here; only the values supplied
//! through [`PromptContext`] can ever appear in the result.
//!
//! The typed API is consumed by UI modules wired up separately, so it is not
//! referenced from `main` in every build of this crate yet.
#![allow(dead_code)]

const REDACTION: &str = "[redacted]";
const DEFAULT_ASK: &str = "Explain this in beginner terms, identify the single biggest bottleneck, suggest 2-3 concrete index/query changes, and explain how EXPLAIN differs from EXPLAIN ANALYZE. Do not invent schema details.";

pub const MAX_PROMPT_BYTES: usize = 8192;
pub const MAX_RAW_LINES: usize = 200;
const TRUNCATION_MARKER: &str = "…[truncated]…";

pub struct PromptContext<'a> {
    pub title: &'a str,
    pub sql: Option<&'a str>,
    pub mode: Option<&'a str>,
    pub details: Vec<(&'a str, String)>,
    pub raw: Option<&'a str>,
    pub ask: &'a str,
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
}

fn is_email_local(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
}

fn collect_connection_strings(bytes: &[u8], ranges: &mut Vec<(usize, usize)>) {
    const SCHEMES: [&[u8]; 9] = [
        b"mysql://",
        b"mariadb://",
        b"postgres://",
        b"postgresql://",
        b"sqlite://",
        b"mongodb+srv://",
        b"mongodb://",
        b"redis://",
        b"amqp://",
    ];
    let lower: Vec<u8> = bytes.iter().map(|b| b.to_ascii_lowercase()).collect();
    for scheme in SCHEMES {
        let mut from = 0usize;
        while let Some(pos) = find_bytes(&lower[from..], scheme) {
            let start = from + pos;
            let mut end = start + scheme.len();
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b'`')
                {
                    break;
                }
                end += 1;
            }
            ranges.push((start, end));
            from = end.max(start + scheme.len());
        }
    }
}

fn collect_host_port_user(bytes: &[u8], ranges: &mut Vec<(usize, usize)>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() && (i == 0 || !is_host_char(bytes[i - 1])) {
            let start = i;
            let mut j = i;
            while j < bytes.len() && is_host_char(bytes[j]) {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b':' {
                let digits_start = j + 1;
                let mut k = digits_start;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k > digits_start && k < bytes.len() && bytes[k] == b'/' {
                    let user_start = k + 1;
                    let mut m = user_start;
                    while m < bytes.len()
                        && (bytes[m].is_ascii_alphanumeric()
                            || matches!(bytes[m], b'_' | b'.' | b'@' | b'-' | b'%'))
                    {
                        m += 1;
                    }
                    if m > user_start && bytes[start..j].iter().any(|b| b.is_ascii_alphabetic()) {
                        ranges.push((start, m));
                        i = m;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
}

fn collect_emails(bytes: &[u8], ranges: &mut Vec<(usize, usize)>) {
    for at in 0..bytes.len() {
        if bytes[at] != b'@' {
            continue;
        }
        let mut start = at;
        while start > 0 && is_email_local(bytes[start - 1]) {
            start -= 1;
        }
        if start == at {
            continue;
        }
        let mut end = at + 1;
        while end < bytes.len() && is_email_domain(bytes[end]) {
            end += 1;
        }
        let domain = &bytes[at + 1..end];
        if let Some(dot) = domain.iter().rposition(|b| *b == b'.') {
            let tld = &domain[dot + 1..];
            if tld.len() >= 2 && tld.iter().all(|b| b.is_ascii_alphabetic()) {
                ranges.push((start, end));
            }
        }
    }
}

fn collect_assignments(input: &str, ranges: &mut Vec<(usize, usize)>) {
    const SENSITIVE: [&[u8]; 17] = [
        b"client_secret",
        b"refresh_token",
        b"access_token",
        b"private_key",
        b"credentials",
        b"secret_key",
        b"auth_token",
        b"passphrase",
        b"access_key",
        b"password",
        b"api_key",
        b"api-key",
        b"apikey",
        b"passwd",
        b"secret",
        b"token",
        b"pwd",
    ];
    let lower = input.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut keyword_len = 0usize;
        for keyword in SENSITIVE {
            if i + keyword.len() <= bytes.len() && &bytes[i..i + keyword.len()] == keyword {
                keyword_len = keyword.len();
                break;
            }
        }
        if keyword_len == 0 && i + 3 <= bytes.len() && &bytes[i..i + 3] == b"key" {
            let before = if i >= 12 {
                &lower[i - 12..i]
            } else {
                &lower[..i]
            };
            if ["api", "private", "access", "secret", "encrypt"]
                .iter()
                .any(|prefix| before.contains(prefix))
            {
                keyword_len = 3;
            }
        }
        if keyword_len == 0 {
            i += 1;
            continue;
        }
        if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
            i += 1;
            continue;
        }

        let mut j = i + keyword_len;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }
        if j >= bytes.len() || !matches!(bytes[j], b'=' | b':') {
            i += 1;
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }

        if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
            let quote = bytes[j];
            let mut end = j + 1;
            while end < bytes.len() && bytes[end] != quote && bytes[end] != b'\n' {
                end += 1;
            }
            if end > j + 1 {
                ranges.push((j + 1, end));
            }
            i = end + 1;
            continue;
        }

        let mut end = j;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && !matches!(bytes[end], b',' | b';' | b')' | b']' | b'}')
        {
            end += 1;
        }
        if end > j {
            ranges.push((j, end));
        }
        i = end.max(i + 1);
    }
}

fn collect_long_tokens(bytes: &[u8], ranges: &mut Vec<(usize, usize)>) {
    let mut i = 0usize;
    while i < bytes.len() {
        if !is_token_char(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        while end < bytes.len() && is_token_char(bytes[end]) {
            end += 1;
        }
        let slice = &bytes[start..end];
        let has_digit = slice.iter().any(|b| b.is_ascii_digit());
        let has_alpha = slice.iter().any(|b| b.is_ascii_alphabetic());
        let all_hex = slice.iter().all(|b| b.is_ascii_hexdigit());
        let length = end - start;
        if (length >= 40 && has_digit && has_alpha) || (length >= 32 && has_digit && all_hex) {
            ranges.push((start, end));
        }
        i = end;
    }
}

fn is_categorical_literal(content: &[u8]) -> bool {
    if content.is_empty() || content.len() > 12 {
        return false;
    }
    if !content
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    content.iter().any(|b| b.is_ascii_alphabetic()) || content.len() <= 4
}

fn collect_quoted_literals(bytes: &[u8], ranges: &mut Vec<(usize, usize)>) {
    for quote in [b'\'', b'"'] {
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] != quote {
                i += 1;
                continue;
            }
            let start = i;
            let mut j = i + 1;
            let mut closed = false;
            while j < bytes.len() {
                if bytes[j] == quote {
                    if j + 1 < bytes.len() && bytes[j + 1] == quote {
                        j += 2;
                        continue;
                    }
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed {
                i = start + 1;
                continue;
            }
            let content = &bytes[start + 1..j];
            if !content.is_empty() && !is_categorical_literal(content) {
                ranges.push((start, j + 1));
            }
            i = j + 1;
        }
    }
}

/// Replaces secrets, connection strings, emails, long opaque tokens and PII
/// bearing quoted literals with `[redacted]`. Unmatched text is byte-for-byte
/// unchanged.
fn redact(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    collect_connection_strings(bytes, &mut ranges);
    collect_host_port_user(bytes, &mut ranges);
    collect_emails(bytes, &mut ranges);
    collect_assignments(input, &mut ranges);
    collect_long_tokens(bytes, &mut ranges);
    collect_quoted_literals(bytes, &mut ranges);
    if ranges.is_empty() {
        return input.to_owned();
    }

    ranges.sort_unstable_by_key(|range| range.0);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }

    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for (start, end) in merged {
        if start > cursor {
            out.push_str(&input[cursor..start]);
        }
        out.push_str(REDACTION);
        cursor = end;
    }
    if cursor < input.len() {
        out.push_str(&input[cursor..]);
    }
    out
}

fn truncate_chars(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_owned()
}

fn is_engine_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "engine" | "version" | "engine/version" | "engine version"
    )
}

/// Builds a compact, human-readable prompt. Every supplied string is redacted
/// first; the raw section is then bounded by lines and by the remaining byte
/// budget, and the whole result is capped at [`MAX_PROMPT_BYTES`].
pub fn build_prompt(ctx: &PromptContext<'_>) -> String {
    let mut prefix = String::new();
    prefix.push_str("# ");
    prefix.push_str(&redact(ctx.title));
    prefix.push('\n');

    let mut context: Vec<String> = Vec::new();
    if let Some(mode) = ctx.mode {
        if !mode.trim().is_empty() {
            context.push(format!("mode: {}", redact(mode.trim())));
        }
    }
    for (label, value) in &ctx.details {
        if is_engine_label(label) {
            context.push(format!("{}: {}", redact(label), redact(value)));
        }
    }
    if !context.is_empty() {
        prefix.push_str("Context: ");
        prefix.push_str(&context.join(" · "));
        prefix.push('\n');
    }

    if let Some(sql) = ctx.sql {
        prefix.push_str("SQL:\n");
        prefix.push_str(&redact(sql));
        prefix.push('\n');
    }

    let other_details: Vec<_> = ctx
        .details
        .iter()
        .filter(|(label, _)| !is_engine_label(label))
        .collect();
    if !other_details.is_empty() {
        prefix.push_str("Details:\n");
        for (label, value) in other_details {
            prefix.push_str("- ");
            prefix.push_str(&redact(label));
            prefix.push_str(": ");
            prefix.push_str(&redact(value));
            prefix.push('\n');
        }
    }

    let ask = if ctx.ask.trim().is_empty() {
        DEFAULT_ASK
    } else {
        ctx.ask
    };
    let mut suffix = String::from("\nAsk:\n");
    suffix.push_str(&redact(ask));
    suffix.push('\n');

    let body_budget = MAX_PROMPT_BYTES.saturating_sub(suffix.len());
    let mut out = prefix;
    if let Some(raw) = ctx.raw {
        let redacted = redact(raw);
        let lines: String = redacted
            .lines()
            .take(MAX_RAW_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str("Raw:\n");
        let budget = body_budget.saturating_sub(out.len() + TRUNCATION_MARKER.len());
        let mut raw_part = truncate_chars(&lines, budget);
        if raw_part.len() < lines.len() {
            raw_part.push_str(TRUNCATION_MARKER);
        }
        out.push_str(&raw_part);
    }

    if out.len() > body_budget {
        let mut cut = body_budget.saturating_sub(TRUNCATION_MARKER.len());
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
        out.push_str(TRUNCATION_MARKER);
    }
    out.push_str(&suffix);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(
        title: &'a str,
        sql: Option<&'a str>,
        mode: Option<&'a str>,
        details: Vec<(&'a str, String)>,
        raw: Option<&'a str>,
        ask: &'a str,
    ) -> PromptContext<'a> {
        PromptContext {
            title,
            sql,
            mode,
            details,
            raw,
            ask,
        }
    }

    #[test]
    fn redacts_password_assignment() {
        let out = build_prompt(&context(
            "t",
            None,
            None,
            vec![],
            Some("password=supersecret123"),
            "a",
        ));
        assert!(out.contains(REDACTION));
        assert!(!out.contains("supersecret123"));
    }

    #[test]
    fn redacts_key_token_and_secret_assignments() {
        let raw = "api_key = \"abc123xyz\"\ntoken: tok_9876543210\nsecret: hunter2\nkey: none";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(out.contains("abc123xyz") == false);
        assert!(!out.contains("tok_9876543210"));
        assert!(!out.contains("hunter2"));
        assert!(
            out.contains("key: none"),
            "plain EXPLAIN key text must survive"
        );
        assert!(out.matches(REDACTION).count() >= 3);
    }

    #[test]
    fn redacts_connection_strings() {
        let raw = "dsn mysql://admin:hunter2@10.0.0.5:3306/tenantdb here";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(!out.contains("mysql://"));
        assert!(!out.contains("hunter2"));
        assert!(!out.contains("10.0.0.5"));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn redacts_host_port_user_pattern() {
        let raw = "target db.internal:3306/appuser reachable";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(!out.contains("db.internal:3306/appuser"));
        assert!(!out.contains("appuser"));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn redacts_email_addresses() {
        let raw = "contact jane.doe@example.com for access";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(!out.contains("jane.doe@example.com"));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn redacts_long_hex_and_base64_tokens() {
        let raw = "hash 0123456789abcdef0123456789abcdef01234567\nblob QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo0NTY3ODkw";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(!out.contains("0123456789abcdef0123456789abcdef01234567"));
        assert!(!out.contains("QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo0NTY3ODkw"));
        assert!(out.matches(REDACTION).count() >= 2);
    }

    #[test]
    fn redacts_quoted_pii_literals() {
        let sql = "SELECT * FROM candidates WHERE name = 'Jane Doe' AND employer = 'Acme Corp' AND phone = '+1 555 123 4567'";
        let out = build_prompt(&context("t", Some(sql), None, vec![], None, "a"));
        for pii in ["Jane Doe", "Acme Corp", "+1 555 123 4567"] {
            assert!(!out.contains(pii), "leaked: {pii}");
        }
        assert!(out.matches(REDACTION).count() >= 3);
    }

    #[test]
    fn redacts_literal_with_escaped_quotes() {
        let sql = "SELECT * FROM candidates WHERE last_name = 'O''Brien'";
        let out = build_prompt(&context("t", Some(sql), None, vec![], None, "a"));
        assert!(!out.contains("O''Brien"));
        assert!(!out.contains("Brien"));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn redacts_long_pii_literal() {
        let pii = "1234 Elm Street, Apt 5B, Springfield, IL 62704";
        let sql = format!("SELECT * FROM candidates WHERE address = '{pii}'");
        let out = build_prompt(&context("t", Some(&sql), None, vec![], None, "a"));
        assert!(!out.contains(pii));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn redacts_double_quoted_pii_identifier() {
        let sql = "SELECT * FROM t WHERE \"Jane Doe\" = 1";
        let out = build_prompt(&context("t", Some(sql), None, vec![], None, "a"));
        assert!(!out.contains("Jane Doe"));
        assert!(out.contains(REDACTION));
    }

    #[test]
    fn preserves_short_categorical_literals() {
        let sql =
            "SELECT \"id\" FROM orders WHERE status = 'active' AND flag = 'Y' AND code = 'NEW'";
        let out = build_prompt(&context("t", Some(sql), None, vec![], None, "a"));
        assert!(out.contains(sql));
        assert!(!out.contains(REDACTION));
    }

    #[test]
    fn preserves_plain_text_byte_for_byte() {
        let raw = "table customers · ALL\nfiltered: 85%\nkey: idx_orders";
        let out = build_prompt(&context("t", None, None, vec![], Some(raw), "a"));
        assert!(out.contains("table customers · ALL\nfiltered: 85%\nkey: idx_orders"));
    }

    #[test]
    fn bounds_raw_to_max_lines() {
        let raw = (0..250)
            .map(|i| format!("line {}", i))
            .collect::<Vec<_>>()
            .join("\n");
        let out = build_prompt(&context("t", None, None, vec![], Some(&raw), "a"));
        assert!(out.contains("line 199"));
        assert!(!out.contains("line 200"));
        assert!(out.len() <= MAX_PROMPT_BYTES);
    }

    #[test]
    fn bounds_output_to_max_bytes_with_marker() {
        let huge = "x".repeat(20000);
        let out = build_prompt(&context("t", None, None, vec![], Some(&huge), "a"));
        assert!(out.len() <= MAX_PROMPT_BYTES);
        assert!(out.contains(TRUNCATION_MARKER));
        assert!(out.contains("\nAsk:\na\n"));
    }

    #[test]
    fn large_sql_without_raw_keeps_complete_ask() {
        let ask = "KEEP THIS ASK INTACT";
        let sql = format!("SELECT {} FROM t", "x".repeat(20_000));
        let out = build_prompt(&context("t", Some(&sql), None, vec![], None, ask));
        assert!(out.len() <= MAX_PROMPT_BYTES);
        assert!(out.contains(TRUNCATION_MARKER));
        assert!(out.ends_with("\nAsk:\nKEEP THIS ASK INTACT\n"));
    }

    #[test]
    fn bounds_on_char_boundary() {
        let huge = "é".repeat(9000);
        let out = build_prompt(&context("t", None, None, vec![], Some(&huge), "a"));
        assert!(out.len() <= MAX_PROMPT_BYTES);
        assert!(out.is_char_boundary(out.len()));
        assert!(out.contains(TRUNCATION_MARKER));
    }

    #[test]
    fn copies_sql_exactly() {
        let sql = "SELECT id, name FROM users WHERE status = 'active' ORDER BY id LIMIT 10";
        let out = build_prompt(&context(
            "Slow report",
            Some(sql),
            None,
            vec![],
            None,
            "custom ask",
        ));
        assert!(out.contains("SQL:\n"));
        assert!(out.contains(sql));
        assert!(out.contains("custom ask"));
        assert!(!out.contains(DEFAULT_ASK));
    }

    #[test]
    fn renders_title_mode_engine_and_details() {
        let details = vec![
            ("Engine", "MySQL 8.0.36".to_owned()),
            ("Rows", "1,204".to_owned()),
        ];
        let out = build_prompt(&context(
            "Plan review",
            None,
            Some("read-only"),
            details,
            None,
            "why",
        ));
        assert!(out.starts_with("# Plan review\n"));
        assert!(out.contains("Context: mode: read-only · Engine: MySQL 8.0.36"));
        assert!(out.contains("Details:\n- Rows: 1,204"));
    }

    #[test]
    fn uses_default_ask_when_empty() {
        for ask in ["", "   "] {
            let out = build_prompt(&context("t", None, None, vec![], None, ask));
            assert!(out.contains(DEFAULT_ASK));
        }
    }

    #[test]
    fn no_secret_leakage_across_all_sections() {
        let raw = "password=supersecret123\nmysql://admin:hunter2@10.0.0.5:3306/db\njane@example.com\ntoken: abcdef1234567890abcdef1234567890abcdef";
        let details = vec![("note", "contact jane@example.com".to_owned())];
        let out = build_prompt(&context(
            "secret review",
            Some("SELECT 1"),
            Some("key: none"),
            details,
            Some(raw),
            "explain",
        ));
        for secret in [
            "supersecret123",
            "hunter2",
            "jane@example.com",
            "10.0.0.5:3306",
            "abcdef1234567890abcdef1234567890abcdef",
        ] {
            assert!(!out.contains(secret), "leaked: {secret}");
        }
        assert!(out.matches(REDACTION).count() >= 5);
    }
}
