//! Bounded, presentation-only JSON detection and formatting for inspector cells.
//!
//! This module never changes the cell's canonical string. Callers must continue
//! to use `InspectorCell::value` for copy, filtering, editing and export.
use rune_kit::Kit;
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

pub const MAX_HEURISTIC_VALUE_BYTES: usize = 1_048_576;
pub const LONG_TEXT_CHARACTER_THRESHOLD: usize = 240;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Boolean(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<JsonObjectMember>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonObjectMember {
    pub key: String,
    pub value: JsonValue,
}

impl JsonValue {
    /// Compact text form. This is presentation text and is never a copy source.
    pub fn leaf_value(&self) -> String {
        match self {
            Self::Null => "null".into(),
            Self::Boolean(value) => value.to_string(),
            Self::Number(value) => value.clone(),
            Self::String(value) => format!("\"{value}\""),
            Self::Array(items) => format!("[{}]", items.len()),
            Self::Object(items) => format!("{{{}}}", items.len()),
        }
    }
}

pub fn is_typed_json_column(column_type: &str) -> bool {
    matches!(
        column_type.trim().to_ascii_lowercase().as_str(),
        "json" | "jsonb"
    )
}

/// Parse object/array JSON only. Heuristic text must be complete and at most 1 MiB;
/// typed JSON is trusted by declared type, matching the Swift detector.
pub fn tree_if_eligible(column_type: &str, value: &str, is_complete: bool) -> Option<JsonValue> {
    if !is_typed_json_column(column_type)
        && (!is_complete || value.len() > MAX_HEURISTIC_VALUE_BYTES)
    {
        return None;
    }
    let parsed: Value = serde_json::from_str(value.trim()).ok()?;
    if !parsed.is_array() && !parsed.is_object() {
        return None;
    }
    Some(convert(parsed))
}

fn convert(value: Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(value) => JsonValue::Boolean(value),
        Value::Number(value) => JsonValue::Number(value.to_string()),
        Value::String(value) => JsonValue::String(value),
        Value::Array(values) => JsonValue::Array(values.into_iter().map(convert).collect()),
        Value::Object(values) => {
            let mut members = values
                .into_iter()
                .map(|(key, value)| JsonObjectMember {
                    key,
                    value: convert(value),
                })
                .collect::<Vec<_>>();
            members.sort_by(|left, right| left.key.cmp(&right.key));
            JsonValue::Object(members)
        }
    }
}

/// Swift `String.count` counts extended grapheme clusters; use the same unit.
pub fn character_count_caption(value: &str, was_truncated: bool) -> Option<String> {
    let count = UnicodeSegmentation::graphemes(value, true).count();
    if !was_truncated && count <= LONG_TEXT_CHARACTER_THRESHOLD {
        return None;
    }
    let grouped = count
        .to_string()
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(std::str::from_utf8)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .join(",");
    Some(if count == 1 {
        "1 character".into()
    } else {
        format!("{grouped} characters")
    })
}

/// Pretty-printed JSON plus syntax spans, matching the cell-details modal's
/// formatted view. `None` when the value does not parse as JSON.
pub fn formatted_json(source: &str, kit: &Kit) -> Option<(String, Vec<rune::Span>)> {
    if source.len() > 16 * 1024 * 1024 {
        return None;
    }
    let value: Value = serde_json::from_str(source).ok()?;
    let pretty = serde_json::to_string_pretty(&value).ok()?;
    let highlights = rune_kit::syntax::highlight(Some("json"), &pretty);
    let spans = rune_kit::syntax::SyntaxTheme::from_kit(kit).spans(&highlights, 0);
    Some((pretty, spans))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_json_requires_valid_container_and_heuristics_require_completeness_and_cap() {
        assert!(tree_if_eligible(" jsonb ", " {\"b\":true,\"a\":[null,2]} ", false).is_some());
        for scalar in ["1", "true", "null", "\"x\"", ""] {
            assert!(tree_if_eligible("JSON", scalar, true).is_none());
        }
        assert!(tree_if_eligible("TEXT", "{\"a\":1}", true).is_some());
        assert!(tree_if_eligible("TEXT", "{\"a\":1}", false).is_none());
        let oversized = format!("{{\"x\":\"{}\"}}", "x".repeat(MAX_HEURISTIC_VALUE_BYTES));
        assert!(tree_if_eligible("TEXT", &oversized, true).is_none());
        assert!(tree_if_eligible("JSON", &oversized, true).is_some());
    }

    #[test]
    fn malformed_and_scalar_values_never_produce_a_tree() {
        for raw in ["{not json", "{\"a\":", "[]x", "true", "42", "\"text\""] {
            assert_eq!(tree_if_eligible("longtext", raw, true), None, "{raw:?}");
            assert_eq!(tree_if_eligible("JSON", raw, true), None, "{raw:?}");
        }
        assert!(tree_if_eligible("longtext", r#"{"background_tracing_id":1}"#, true).is_some());
    }

    #[test]
    fn parsed_tree_sorts_keys_and_formats_without_touching_raw_input() {
        let raw = " {\"z\": 1, \"a\": [true, null]} ";
        let tree = tree_if_eligible("JSON", raw, true).unwrap();
        let JsonValue::Object(members) = tree else {
            panic!("object expected")
        };
        assert_eq!(
            members.iter().map(|m| m.key.as_str()).collect::<Vec<_>>(),
            ["a", "z"]
        );
        assert_eq!(members[0].value.leaf_value(), "[2]");
        assert_eq!(raw, " {\"z\": 1, \"a\": [true, null]} "); // canonical copy source stays verbatim
    }

    #[test]
    fn captions_match_swift_character_counts_and_truncation_labels() {
        assert_eq!(
            character_count_caption(&"x".repeat(241), false).as_deref(),
            Some("241 characters")
        );
        assert_eq!(
            character_count_caption(&"🌍".repeat(241), false).as_deref(),
            Some("241 characters")
        );
        assert_eq!(
            character_count_caption("short", true).as_deref(),
            Some("5 characters")
        );
        assert_eq!(character_count_caption("short", false), None);
    }

    #[test]
    fn formatted_json_pretty_prints_and_produces_syntax_spans() {
        let kit = Kit::neutral(true);
        let (pretty, spans) = formatted_json(r#"{"b":2,"a":[true,null]}"#, &kit).unwrap();
        assert!(
            pretty.contains('\n'),
            "formatted JSON is multi-line: {pretty}"
        );
        assert!(pretty.contains("\"a\""));
        assert!(!spans.is_empty(), "JSON tokens keep their syntax colours");
        assert!(formatted_json("ordinary  text", &kit).is_none());
        assert!(formatted_json("{not json", &kit).is_none());
    }
}
