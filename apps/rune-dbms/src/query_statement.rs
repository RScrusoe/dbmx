//! SQL editor statement selection. This intentionally mirrors the editor's
//! client-side splitting convention; engine policy remains authoritative.

use std::ops::Range;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SqlStatement {
    pub text: String,
    /// UTF-8 byte range in the original source, including a separator when
    /// present (so a caret on `;` belongs to the preceding statement).
    pub byte_range: Range<usize>,
}

pub fn statements(source: &str) -> Vec<SqlStatement> {
    let bytes = source.as_bytes();
    let mut output = Vec::new();
    let (mut start, mut i) = (0, 0);
    let (mut quote, mut comment) = (0u8, 0u8); // quote: ', ", `; comment: line/block
    let mut has_code = false;
    let mut delimiter = ";".to_owned();
    let mut line_start = true;

    fn append(
        source: &str,
        start: usize,
        end: usize,
        range_end: usize,
        has_code: bool,
        out: &mut Vec<SqlStatement>,
    ) {
        if !has_code {
            return;
        }
        let raw = &source[start..end];
        let text = raw.trim();
        if !text.is_empty() {
            out.push(SqlStatement {
                text: text.to_owned(),
                byte_range: start..range_end,
            });
        }
    }
    fn line_end(bytes: &[u8], mut i: usize) -> usize {
        while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
            i += 1;
        }
        i
    }

    while i < bytes.len() {
        let c = bytes[i];
        if comment == 1 {
            if c == b'\n' || c == b'\r' {
                comment = 0;
                line_start = true;
            } else {
                line_start = false;
            }
            i += 1;
            continue;
        }
        if comment == 2 {
            if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                comment = 0;
                i += 2;
            } else {
                line_start = c == b'\n' || c == b'\r';
                i += 1;
            }
            continue;
        }
        if quote != 0 {
            if c == b'\\' && quote != b'`' {
                i += (bytes.len() - i).min(2);
            } else if c == quote {
                if bytes.get(i + 1) == Some(&quote) {
                    i += 2;
                } else {
                    quote = 0;
                    i += 1;
                }
            } else {
                i += 1;
            }
            line_start = false;
            continue;
        }

        if line_start {
            let mut cursor = i;
            while matches!(bytes.get(cursor), Some(b' ' | b'\t')) {
                cursor += 1;
            }
            if source.get(cursor..).is_some_and(|s| {
                s.get(..9)
                    .is_some_and(|v| v.eq_ignore_ascii_case("delimiter"))
            }) {
                let after = cursor + 9;
                if after == bytes.len()
                    || matches!(bytes[after], b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
                {
                    append(source, start, i, i, has_code, &mut output);
                    let end = line_end(bytes, after);
                    let token = source[after..end].trim();
                    delimiter = if token.is_empty() {
                        ";".to_owned()
                    } else {
                        token.to_owned()
                    };
                    i = end;
                    if bytes.get(i) == Some(&b'\r') {
                        i += 1;
                    }
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
                    }
                    start = i;
                    has_code = false;
                    line_start = true;
                    continue;
                }
            }
        }

        if bytes[i..].starts_with(delimiter.as_bytes()) {
            let end = i + delimiter.len();
            append(source, start, i, end, has_code, &mut output);
            i = end;
            start = i;
            has_code = false;
            line_start = false;
        } else if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
            comment = 1;
            line_start = false;
            i += 2;
        } else if c == b'#' {
            comment = 1;
            line_start = false;
            i += 1;
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            comment = 2;
            line_start = false;
            i += 2;
        } else if matches!(c, b'\'' | b'"' | b'`') {
            quote = c;
            has_code = true;
            line_start = false;
            i += 1;
        } else {
            if !c.is_ascii_whitespace() {
                has_code = true;
            }
            line_start = c == b'\n' || c == b'\r';
            i += 1;
        }
    }
    append(
        source,
        start,
        source.len(),
        source.len(),
        has_code,
        &mut output,
    );
    output
}

/// Validate a candidate "run selection" snippet. Returns the one trimmed
/// statement only when the text holds exactly one executable statement; `None`
/// for empty, whitespace/comment-only, or multi-statement selections. This
/// reuses the editor's own splitter so a selection cannot bypass the
/// single-statement gate that the engine's policy path assumes.
pub fn single_statement(selection: &str) -> Option<String> {
    let mut parts = statements(selection);
    if parts.len() != 1 {
        return None;
    }
    Some(parts.remove(0).text)
}

/// Select the statement at a Swift-compatible UTF-16 caret offset. Separator
/// characters belong to the preceding statement; blank gaps choose the next.
pub fn statement_at_utf16(
    source: &str,
    parts: &[SqlStatement],
    offset: usize,
) -> Option<SqlStatement> {
    if parts.is_empty() {
        return None;
    }
    let clamped = offset.min(source.encode_utf16().count());
    let byte_offset = source
        .char_indices()
        .map(|(i, ch)| (i, ch.len_utf16()))
        .scan(0usize, |units, (i, len)| {
            let prior = *units;
            *units += len;
            Some((i, prior, *units))
        })
        .find_map(|(i, prior, next)| (clamped >= prior && clamped < next).then_some(i))
        .unwrap_or(source.len());
    parts
        .iter()
        .find(|p| byte_offset >= p.byte_range.start && byte_offset < p.byte_range.end)
        .or_else(|| parts.iter().find(|p| p.byte_range.start > byte_offset))
        .or_else(|| parts.last())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_only_tails_are_not_executed_and_caret_falls_back_to_prior_statement() {
        for tail in [
            "-- trailing; comment",
            "# trailing; comment",
            "/* trailing; comment */",
        ] {
            let source = format!("SELECT 1; {tail}");
            let parts = statements(&source);
            assert_eq!(parts.len(), 1, "{tail}");
            assert_eq!(parts[0].text, "SELECT 1");
            for offset in 10..=source.encode_utf16().count() {
                assert_eq!(
                    statement_at_utf16(&source, &parts, offset).unwrap().text,
                    "SELECT 1"
                );
            }
            assert!(statements(tail).is_empty());
        }
    }

    #[test]
    fn mirrors_editor_quote_comment_and_delimiter_cases() {
        let sql =
            "SELECT 'a;b'; SELECT \"c;d\"; SELECT `x;y`; SELECT 'it''s'; -- tail;\n# c;\nSELECT 2;";
        assert_eq!(
            statements(sql)
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            [
                "SELECT 'a;b'",
                "SELECT \"c;d\"",
                "SELECT `x;y`",
                "SELECT 'it''s'",
                "-- tail;\n# c;\nSELECT 2"
            ]
        );
        let procedure = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END //\nDELIMITER ;\nSELECT 3;";
        assert_eq!(
            statements(procedure)
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            [
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
                "SELECT 3"
            ]
        );
    }

    #[test]
    fn selects_statement_on_separator_and_gap_and_handles_utf16() {
        let sql = "SELECT '😀';\n\nSELECT 2;";
        let parts = statements(sql);
        let semi = sql.find(';').unwrap();
        assert_eq!(
            statement_at_utf16(sql, &parts, sql[..semi].encode_utf16().count())
                .unwrap()
                .text,
            "SELECT '😀'"
        );
        let second = sql.find("SELECT 2").unwrap();
        assert_eq!(
            statement_at_utf16(sql, &parts, sql[..second].encode_utf16().count())
                .unwrap()
                .text,
            "SELECT 2"
        );
        assert_eq!(
            statement_at_utf16(sql, &parts, usize::MAX).unwrap().text,
            "SELECT 2"
        );
    }

    #[test]
    fn escaped_quotes_unterminated_quotes_and_delimiter_line_start_match_swift() {
        let escaped = "SELECT 'it\\';still'; SELECT `a``;b`; SELECT \"x\\\";y\"";
        assert_eq!(statements(escaped).len(), 3);
        let unterminated = "SELECT 'unfinished; SELECT 2";
        assert_eq!(
            statements(unterminated)
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            [unterminated]
        );
        let not_directive = "SELECT 1; DELIMITER //\nSELECT 2 //";
        assert_eq!(
            statements(not_directive)
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>(),
            ["SELECT 1", "DELIMITER //\nSELECT 2 //"]
        );
    }

    #[test]
    fn single_statement_accepts_exactly_one_executable_statement() {
        assert_eq!(
            single_statement("  SELECT 1;  ").as_deref(),
            Some("SELECT 1")
        );
        assert_eq!(
            single_statement("SELECT 'a;b' -- keep").as_deref(),
            Some("SELECT 'a;b' -- keep")
        );
        assert_eq!(
            single_statement("UPDATE t SET x = 1").as_deref(),
            Some("UPDATE t SET x = 1")
        );
    }

    #[test]
    fn single_statement_rejects_empty_comment_only_and_multi_statement_text() {
        assert_eq!(single_statement(""), None);
        assert_eq!(single_statement("   \n\t "), None);
        assert_eq!(single_statement("-- only a comment"), None);
        assert_eq!(single_statement("/* only a comment */"), None);
        assert_eq!(single_statement("SELECT 1; SELECT 2"), None);
        assert_eq!(single_statement("SELECT 1;\nSELECT 2;"), None);
        assert_eq!(
            single_statement("DELIMITER //\nSELECT 1 //\nSELECT 2 //"),
            None
        );
    }
}
