//! The Rune SQL editor's colour-only port of `DBMSUI.SQLHighlighter`.
//!
//! Ranges are UTF-8 byte offsets for Rune's `Span` API. The scanner only starts or
//! ends tokens on ASCII delimiters, so even non-ASCII text inside strings/comments
//! remains on valid UTF-8 boundaries.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Keyword,
    Function,
    String,
    Number,
    Comment,
}

const KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "null", "is", "in", "like", "between", "order",
    "group", "by", "having", "limit", "offset", "join", "left", "right", "inner", "outer", "cross",
    "on", "as", "distinct", "case", "when", "then", "else", "end", "union", "all", "exists", "asc",
    "desc", "with",
];

const FUNCTIONS: &[&str] = &[
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "coalesce",
    "ifnull",
    "nullif",
    "cast",
    "concat",
    "substring",
    "trim",
    "upper",
    "lower",
    "length",
    "round",
    "abs",
    "now",
    "date_format",
    "unix_timestamp",
    "left",
    "right",
    "locate",
    "replace",
    "if",
];

#[derive(Clone, Copy)]
struct Palette {
    keyword: Color,
    function: Color,
    string: Color,
    number: Color,
    comment: Color,
}

impl Palette {
    fn new(dark: bool) -> Self {
        let parse = |(light, dark_color): (&str, &str)| {
            crate::theme::color(if dark { dark_color } else { light })
        };
        Self {
            keyword: parse(crate::theme::syntax::KEYWORD),
            function: parse(crate::theme::syntax::FUNCTION),
            string: parse(crate::theme::syntax::STRING),
            number: parse(crate::theme::syntax::NUMBER),
            comment: if dark {
                Color::WHITE.alpha(0.38)
            } else {
                Color::BLACK.alpha(0.40)
            },
        }
    }

    fn color(self, kind: Kind) -> Color {
        match kind {
            Kind::Keyword => self.keyword,
            Kind::Function => self.function,
            Kind::String => self.string,
            Kind::Number => self.number,
            Kind::Comment => self.comment,
        }
    }
}

thread_local! {
    // Per-line token cache. A keystroke changes one line, so an unchanged
    // 200 KB script re-uses every other line's tokens instead of rescanning
    // the whole document. Lines are cached only when they start and end in the
    // default scanner state, so a cache hit can never hide the start of a
    // multi-line string or block comment.
    static LINES: RefCell<LineCache> = RefCell::new(LineCache::default());
}

const MAX_CACHED_LINES: usize = 4096;

/// Scanner state at a line boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Scan {
    /// Open quote byte while inside a string, else 0.
    quote: u8,
    /// Inside a `/* ... */` comment.
    block_comment: bool,
}

type LineTokens = Vec<(Range<usize>, Kind)>;

#[derive(Default)]
struct LineCache {
    lines: std::collections::HashMap<String, Rc<LineTokens>>,
    order: std::collections::VecDeque<String>,
    #[cfg(test)]
    tokenized_lines: usize,
}

impl LineCache {
    fn get(&self, line: &str) -> Option<Rc<LineTokens>> {
        self.lines.get(line).cloned()
    }

    fn insert(&mut self, line: String, tokens: Rc<LineTokens>) {
        if self.lines.insert(line.clone(), tokens).is_none() {
            self.order.push_back(line);
        }
        while self.order.len() > MAX_CACHED_LINES {
            if let Some(oldest) = self.order.pop_front() {
                self.lines.remove(&oldest);
            }
        }
    }
}

pub(super) fn spans(source: &str, dark: bool) -> Vec<Span> {
    let palette = Palette::new(dark);
    let mut spans = Vec::new();
    let mut scan = Scan::default();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let entry = scan;
        let cached = if entry == Scan::default() {
            LINES.with(|cache| cache.borrow().get(line))
        } else {
            None
        };
        let tokens = match cached {
            Some(tokens) => tokens,
            None => {
                let mut current = entry;
                let tokens = tokenize_line(line, &mut current);
                let tokens = Rc::new(tokens);
                if entry == Scan::default() && current == Scan::default() {
                    LINES.with(|cache| cache.borrow_mut().insert(line.to_owned(), tokens.clone()));
                }
                #[cfg(test)]
                LINES.with(|cache| cache.borrow_mut().tokenized_lines += 1);
                scan = current;
                tokens
            }
        };
        spans.extend(tokens.iter().map(|(range, kind)| {
            let mut span = Span::new(offset + range.start, offset + range.end);
            span.color = Some(palette.color(*kind));
            span
        }));
        offset += line.len();
    }
    spans
}

#[cfg(test)]
fn take_tokenized_lines() -> usize {
    LINES.with(|cache| std::mem::take(&mut cache.borrow_mut().tokenized_lines))
}

/// Tokens of a whole source, split per line with the same scanner state the
/// per-frame highlighter carries. Kept as the reference the parity tests read.
fn tokens(source: &str) -> Vec<(Range<usize>, Kind)> {
    let mut scan = Scan::default();
    let mut found = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        for (range, kind) in tokenize_line(line, &mut scan) {
            found.push((offset + range.start..offset + range.end, kind));
        }
        offset += line.len();
    }
    found
}

fn tokenize_line(line: &str, scan: &mut Scan) -> LineTokens {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut found = Vec::new();

    if scan.block_comment {
        let start = 0;
        let mut closed = false;
        while index < bytes.len() {
            if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                index += 2;
                closed = true;
                break;
            }
            index += 1;
        }
        found.push((start..index, Kind::Comment));
        if !closed {
            return found;
        }
        scan.block_comment = false;
    } else if scan.quote != 0 {
        let start = 0;
        let quote = scan.quote;
        let mut closed = false;
        while index < bytes.len() {
            let inner = bytes[index];
            if inner == b'\\' {
                index = (index + 2).min(bytes.len());
                continue;
            }
            if quote == b'\'' && inner == quote && bytes.get(index + 1) == Some(&quote) {
                index += 2;
                continue;
            }
            index += 1;
            if inner == quote {
                closed = true;
                break;
            }
        }
        found.push((start..index, Kind::String));
        if !closed {
            return found;
        }
        scan.quote = 0;
    }

    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'#' || (byte == b'-' && bytes.get(index + 1) == Some(&b'-')) {
            let start = index;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            found.push((start..index, Kind::Comment));
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            let start = index;
            index += 2;
            let mut closed = false;
            while index < bytes.len() {
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            found.push((start..index, Kind::Comment));
            if !closed {
                scan.block_comment = true;
                return found;
            }
        } else if byte == b'\'' || byte == b'"' {
            let start = index;
            let quote = byte;
            index += 1;
            let mut closed = false;
            while index < bytes.len() {
                let inner = bytes[index];
                if inner == b'\\' {
                    index = (index + 2).min(bytes.len());
                    continue;
                }
                if quote == b'\'' && inner == quote && bytes.get(index + 1) == Some(&quote) {
                    index += 2;
                    continue;
                }
                index += 1;
                if inner == quote {
                    closed = true;
                    break;
                }
            }
            found.push((start..index, Kind::String));
            if !closed {
                scan.quote = quote;
                return found;
            }
        } else if byte.is_ascii_digit() {
            let start = index;
            while index < bytes.len() && is_number_char(bytes[index]) {
                index += 1;
            }
            found.push((start..index, Kind::Number));
        } else if is_word_start(byte) {
            let start = index;
            while index < bytes.len() && is_word_char(bytes[index]) {
                index += 1;
            }
            let word = line[start..index].to_ascii_lowercase();
            let kind = if FUNCTIONS.contains(&word.as_str()) || bytes.get(index) == Some(&b'(') {
                Some(Kind::Function)
            } else if KEYWORDS.contains(&word.as_str()) {
                Some(Kind::Keyword)
            } else {
                None
            };
            if let Some(kind) = kind {
                found.push((start..index, kind));
            }
        } else {
            index += 1;
        }
    }
    found
}

fn is_number_char(byte: u8) -> bool {
    byte.is_ascii_digit()
        || byte == b'.'
        || byte == b'x'
        || (b'a'..=b'f').contains(&byte)
        || (b'A'..=b'F').contains(&byte)
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_word_char(byte: u8) -> bool {
    is_word_start(byte) || byte.is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<(&str, Kind)> {
        tokens(source)
            .into_iter()
            .map(|(range, kind)| (&source[range], kind))
            .collect()
    }

    #[test]
    fn swift_tokenizer_parity_for_keywords_functions_and_identifiers() {
        assert_eq!(
            kinds("select count FROM users WHERE custom_thing(x) and lower_email"),
            vec![
                ("select", Kind::Keyword),
                ("count", Kind::Function),
                ("FROM", Kind::Keyword),
                ("WHERE", Kind::Keyword),
                ("custom_thing", Kind::Function),
                ("and", Kind::Keyword),
            ]
        );
        assert_eq!(
            kinds("SELECT left from t"),
            vec![
                ("SELECT", Kind::Keyword),
                ("left", Kind::Function),
                ("from", Kind::Keyword)
            ]
        );
    }

    #[test]
    fn swift_tokenizer_parity_for_quotes_comments_and_numbers() {
        assert_eq!(
            kinds(
                "SELECT 'it''s 😀' , \"quoted\" 'back\\\\slash' -- note\n/* mid */ # tail\n1, 2.5, 0xFF"
            ),
            vec![
                ("SELECT", Kind::Keyword),
                ("'it''s 😀'", Kind::String),
                ("\"quoted\"", Kind::String),
                ("'back\\\\slash'", Kind::String),
                ("-- note", Kind::Comment),
                ("/* mid */", Kind::Comment),
                ("# tail", Kind::Comment),
                ("1", Kind::Number),
                ("2.5", Kind::Number),
                ("0xFF", Kind::Number),
            ]
        );
    }

    #[test]
    fn unterminated_literals_and_utf8_ranges_stay_bounded() {
        for source in ["SELECT 'é😀", "SELECT \"é😀", "# café 😀"] {
            for (range, _) in tokens(source) {
                assert!(range.start <= range.end && range.end <= source.len());
                assert!(source.is_char_boundary(range.start));
                assert!(source.is_char_boundary(range.end));
            }
        }
        assert_eq!(
            kinds("SELECT 'oops"),
            vec![("SELECT", Kind::Keyword), ("'oops", Kind::String)]
        );
    }

    #[test]
    fn spans_change_only_color() {
        let spans = spans("SELECT 1", true);
        assert_eq!(spans.len(), 2);
        assert_eq!((spans[0].start, spans[0].end), (0, 6));
        assert!(spans.iter().all(|span| span.weight.is_none()
            && !span.mono
            && span.bg.is_none()
            && span.underline.is_none()));
    }

    #[test]
    fn unchanged_script_reuses_cached_lines_and_an_edit_retokenizes_only_its_line() {
        let script = "SELECT count(*) FROM users WHERE id = 1;\n".repeat(400);
        let _ = spans(&script, true);
        let _ = take_tokenized_lines();
        let _ = spans(&script, true);
        assert_eq!(
            take_tokenized_lines(),
            0,
            "an unchanged frame rescans nothing"
        );

        let edited = script.replacen("SELECT count(*)", "SELECT sum(*)", 1);
        let _ = spans(&edited, true);
        assert_eq!(
            take_tokenized_lines(),
            1,
            "only the edited line is rescanned"
        );
    }

    #[test]
    fn multi_line_strings_and_comments_stay_colored_after_a_cache_warm() {
        let sql = "SELECT 'a\nb', \"c\nd\";\n/* x\ny */ SELECT 2; # tail\nSELECT 3";
        let ranges = |spans: &[Span]| {
            spans
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>()
        };
        let first = spans(sql, true);
        let second = spans(sql, true);
        assert_eq!(ranges(&first), ranges(&second));
        assert_eq!(first.len(), second.len());
        assert_eq!(tokens(sql), tokens(sql));
    }

    #[test]
    #[ignore = "benchmark; run with --ignored --nocapture"]
    fn large_script_span_and_statement_timings() {
        use std::time::Instant;

        let unit = "SELECT id, email, created_at FROM users WHERE tenant_id = 42 AND status = 'active' ORDER BY created_at DESC LIMIT 50;\n";
        let script = unit.repeat(200_000 / unit.len() + 1);
        assert!(script.len() >= 200_000);
        let caret = script.len() / 2;

        let started = Instant::now();
        let baseline_tokens = tokens(&script);
        println!(
            "tokens 200 KB, no line cache: {:?} ({} spans)",
            started.elapsed(),
            baseline_tokens.len()
        );

        let started = Instant::now();
        let cold = spans(&script, true);
        println!(
            "spans 200 KB, cold line cache: {:?} ({} spans)",
            started.elapsed(),
            cold.len()
        );

        let mut warm = std::time::Duration::MAX;
        for _ in 0..20 {
            let started = Instant::now();
            let painted = spans(&script, true);
            warm = warm.min(started.elapsed());
            assert_eq!(painted.len(), cold.len());
        }
        println!("spans 200 KB, warm line cache: {warm:?}");

        let started = Instant::now();
        let parts = crate::query_statement::statements(&script);
        println!(
            "statements 200 KB: {:?} ({} statements)",
            started.elapsed(),
            parts.len()
        );

        let started = Instant::now();
        let target =
            crate::query::explain_target(&script, caret, crate::query::StatementSelection::Current);
        let optimized = started.elapsed();

        // Baseline: the previous explain_target materialized every statement's
        // text and then selected one from the copied list.
        let started = Instant::now();
        let baseline = {
            let segments = crate::query_statement::statements(&script);
            let selected: Vec<_> =
                crate::query_statement::statement_at_utf16(&script, &segments, caret)
                    .into_iter()
                    .collect();
            let mut statements = selected.into_iter();
            let first = statements.next();
            if statements.next().is_some() {
                None
            } else {
                first.map(|statement| statement.text)
            }
        };
        println!(
            "explain_target 200 KB: baseline {:?} -> optimized {optimized:?} ({} bytes)",
            started.elapsed(),
            target.as_ref().map_or(0, |target| target.len())
        );
        assert_eq!(target, baseline);
    }
}
