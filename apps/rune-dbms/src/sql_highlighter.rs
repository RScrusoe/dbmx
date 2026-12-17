//! The Rune SQL editor's colour-only port of `DBMSUI.SQLHighlighter`.
//!
//! Ranges are UTF-8 byte offsets for Rune's `Span` API. The scanner only starts or
//! ends tokens on ASCII delimiters, so even non-ASCII text inside strings/comments
//! remains on valid UTF-8 boundaries.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, Span};
use rune_kit::syntax::{Highlighter, Paint};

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
    // Rune's cache is bounded and keys results by highlighter, language and exact source.
    // Distinct keys retain the two appearance palettes without rescanning on each render.
    static LIGHT: Highlighter = Highlighter::new(|_, source| highlights(source, Palette::new(false))).key("mydbms-swift-sql-light-v1");
    static DARK: Highlighter = Highlighter::new(|_, source| highlights(source, Palette::new(true))).key("mydbms-swift-sql-dark-v1");
    // The derived `Vec<Span>` is rebuilt on every call even on a highlight cache
    // hit, so keep the last (source, palette) result ready to clone.
    static SPANS: RefCell<Option<(String, bool, Rc<Vec<Span>>)>> = const { RefCell::new(None) };
}

pub(super) fn spans(source: &str, dark: bool) -> Vec<Span> {
    let cached = SPANS.with(|cell| {
        let cache = cell.borrow();
        cache.as_ref().and_then(|(text, cached_dark, spans)| {
            (text == source && *cached_dark == dark).then(|| spans.clone())
        })
    });
    if let Some(spans) = cached {
        return (*spans).clone();
    }
    let found = if dark {
        DARK.with(|h| h.highlight(Some("mydbms-sql"), source))
    } else {
        LIGHT.with(|h| h.highlight(Some("mydbms-sql"), source))
    };
    let spans: Vec<Span> = found
        .iter()
        .map(|(range, paint)| {
            let color = match paint {
                Paint::Color(color) => *color,
                Paint::Kind(_) => unreachable!("the SQL highlighter emits fixed colors"),
            };
            let mut span = Span::new(range.start, range.end);
            span.color = Some(color);
            span
        })
        .collect();
    SPANS.with(|cell| {
        *cell.borrow_mut() = Some((source.to_owned(), dark, Rc::new(spans.clone())));
    });
    spans
}

fn highlights(source: &str, palette: Palette) -> Vec<(Range<usize>, Paint)> {
    tokens(source)
        .into_iter()
        .map(|(range, kind)| (range, Paint::Color(palette.color(kind))))
        .collect()
}

fn tokens(source: &str) -> Vec<(Range<usize>, Kind)> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut found = Vec::new();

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
            while index < bytes.len() {
                if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                    index += 2;
                    break;
                }
                index += 1;
            }
            found.push((start..index, Kind::Comment));
        } else if byte == b'\'' || byte == b'"' {
            let start = index;
            let quote = byte;
            index += 1;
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
                    break;
                }
            }
            found.push((start..index, Kind::String));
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
            let word = source[start..index].to_ascii_lowercase();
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
}
