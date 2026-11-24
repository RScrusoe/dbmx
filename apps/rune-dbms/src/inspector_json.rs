//! Bounded, presentation-only JSON detection and formatting for inspector cells.
//!
//! This module never changes the cell's canonical string. Callers must continue
//! to use `InspectorCell::value` for copy, filtering, editing and export.
use rune::{col, el, row as ui_row, text, El, GrowthSpec, ScrollSpec};
use rune_kit::{Kit, TreeModel};
use serde_json::Value;
use std::borrow::Cow;
use std::rc::Rc;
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
    pub fn is_container(&self) -> bool {
        matches!(self, Self::Array(_) | Self::Object(_))
    }

    pub fn child_count(&self) -> usize {
        match self {
            Self::Array(items) => items.len(),
            Self::Object(items) => items.len(),
            _ => 0,
        }
    }

    /// Compact tree-row value. This is presentation text and is never a copy source.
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

// Virtualized JSON tree -----------------------------------------------------------------------
//
// The row ids, labels and leaf text below are chosen to match the previous hand-rolled
// recursive renderer exactly, so the mounted output (and the acceptance snapshots that
// describe it) keeps the same content. Only the mounting strategy changes: TreeModel owns
// every node while `virtual_rows` mounts just the rows inside the viewport.

/// The previous renderer stopped after 1,000 nodes and never descended past depth 32.
const MAX_TREE_NODES: usize = 1_000;
const MAX_TREE_DEPTH: usize = 32;
const ROW_HEIGHT: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonTint {
    String,
    Number,
    BooleanOrNull,
    Container,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonTreeNode {
    /// The row id, identical to the previous `row-inspector-json-node-{path}` key.
    pub id: String,
    /// Key name, `$` or `[index]`; identical to the previous label text.
    pub label: String,
    pub leaf_value: String,
    pub tint: JsonTint,
}

/// Stable id for a JSON path. The path is the JSON Pointer used before the migration.
pub fn json_node_id(path: &str) -> String {
    format!("row-inspector-json-node-{path}")
}

fn escaped_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// Build the full tree for one JSON cell. Every container starts expanded so the visible
/// rows match the former always-expanded recursive renderer; users get bounded mounting
/// without a change to what the tree shows by default.
pub fn build_json_tree_model(
    root: &JsonValue,
    model_key: impl Into<String>,
) -> TreeModel<JsonTreeNode> {
    let mut model = TreeModel::new().key(model_key);
    let mut budget = 0usize;
    insert_json_node(&mut model, None, root, "$", "$", 0, &mut budget);
    model.expand_all();
    model
}

fn insert_json_node(
    model: &mut TreeModel<JsonTreeNode>,
    parent: Option<&str>,
    value: &JsonValue,
    label: &str,
    path: &str,
    depth: usize,
    budget: &mut usize,
) {
    *budget += 1;
    let id = json_node_id(path);
    let tint = match value {
        JsonValue::String(_) => JsonTint::String,
        JsonValue::Number(_) => JsonTint::Number,
        JsonValue::Boolean(_) | JsonValue::Null => JsonTint::BooleanOrNull,
        _ => JsonTint::Container,
    };
    model.insert(
        parent,
        id.clone(),
        JsonTreeNode {
            id: id.clone(),
            label: label.to_owned(),
            leaf_value: value.leaf_value(),
            tint,
        },
    );
    if depth >= MAX_TREE_DEPTH || *budget >= MAX_TREE_NODES {
        return;
    }
    match value {
        JsonValue::Object(members) => {
            for member in members {
                if *budget >= MAX_TREE_NODES {
                    break;
                }
                let child_path = format!("{path}/{}", escaped_key(&member.key));
                insert_json_node(
                    model,
                    Some(&id),
                    &member.value,
                    &member.key,
                    &child_path,
                    depth + 1,
                    budget,
                );
            }
        }
        JsonValue::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if *budget >= MAX_TREE_NODES {
                    break;
                }
                let child_path = format!("{path}/{index}");
                insert_json_node(
                    model,
                    Some(&id),
                    item,
                    &format!("[{index}]"),
                    &child_path,
                    depth + 1,
                    budget,
                );
            }
        }
        _ => {}
    }
}

fn tint_color(tint: JsonTint, kit: &Kit) -> rune::Color {
    match tint {
        JsonTint::String => kit.c.success.fg,
        JsonTint::Number => kit.c.warning.fg,
        JsonTint::BooleanOrNull => kit.c.danger.fg,
        JsonTint::Container => kit.c.text_base,
    }
}

/// One virtual row. The label is muted and the value keeps its syntax colour, like
/// Swift's attributed leaf line; both are selectable in one group so a drag spans
/// key, value and neighbouring rows and Cmd+C copies the joined text. `TreeModel`
/// supplies depth, expansion and ids; no per-cell FFI or model rebuild happens here.
pub fn json_tree_row(model: &TreeModel<JsonTreeNode>, row: usize, kit: &Kit, column: usize) -> El {
    let Some((node, state)) = model.row(row) else {
        return el();
    };
    let indent = (state.depth as f32 * 14.0).min(84.0);
    let mut line = ui_row()
        .key(node.id.clone())
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pl(indent)
        .center_y();
    if let Some(open) = state.expanded {
        let node_id = node.id.clone();
        let glyph = if open { "⊟" } else { "⊞" };
        line = line.child(
            text(glyph)
                .key(format!("{node_id}-disclosure"))
                .font(kit.ty.small.mono())
                .color(kit.c.text_muted)
                .on_press_tx(move |s: &mut crate::State, _: &mut rune::Tx| {
                    crate::inspector_dispatch::toggle_json_node(s, column, &node_id);
                }),
        );
    }
    if node.label != "$" {
        line = line.child(
            text(node.label.clone())
                .key(format!("{}-key", node.id))
                .w(140.0)
                .min_w(0.0)
                .truncate()
                .font(kit.ty.small.mono())
                .color(kit.c.text_muted)
                .selectable(true)
                .selection_color(kit.selection()),
        );
    }
    line.child(
        text(node.leaf_value.clone())
            .key(format!("{}-value", node.id))
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .font(kit.ty.small.mono())
            .color(tint_color(node.tint, kit))
            .selectable(true)
            .selection_color(kit.selection()),
    )
}

/// Virtualized tree for one JSON cell. The model is owned by `State` (see
/// `inspector_dispatch::HostState`), so expand/collapse and the scroll position survive
/// rebuilds of the surrounding view. Only visible rows are mounted.
pub fn virtualized_json_tree(s: &crate::State, column: usize, kit: &Kit) -> El {
    let Some(model) = s.inspector_values.json_trees.get(&column) else {
        return el();
    };
    let count = model.visible_len();
    let tree_key = format!("row-inspector-json-tree-{column}");
    let kit = Rc::new(kit.clone());
    // Content-sized like Swift's disclosure tree: a short JSON value gets a
    // short tree, while a large one keeps a bounded, virtualized viewport.
    let height = (count as f32 * ROW_HEIGHT).clamp(ROW_HEIGHT, 280.0);

    col().key(tree_key).w_full().h(height).min_h(0.0).child(
        col()
            .key("viewport")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .selection_group(true)
                    .virtual_rows(
                        count,
                        ROW_HEIGHT,
                        move |s: &crate::State, row| {
                            Cow::Borrowed(
                                s.inspector_values
                                    .json_trees
                                    .get(&column)
                                    .and_then(|model| model.visible_id(row))
                                    .unwrap_or_default(),
                            )
                        },
                        move |s: &crate::State, row| {
                            let Some(model) = s.inspector_values.json_trees.get(&column) else {
                                return el();
                            };
                            json_tree_row(model, row, &kit, column)
                        },
                    ),
            ),
    )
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

    fn tree_for(raw: &str) -> TreeModel<JsonTreeNode> {
        let tree = tree_if_eligible("JSON", raw, true).unwrap();
        build_json_tree_model(&tree, "row-inspector-json-tree-4")
    }

    #[test]
    fn tree_model_keeps_previous_keys_labels_values_and_sorted_order() {
        let model = tree_for(r#"{"b":2,"a":[true,null]}"#);
        assert_eq!(model.visible_len(), 5);
        assert_eq!(model.visible_id(0), Some(json_node_id("$").as_str()));
        let ids = (0..model.visible_len())
            .map(|row| model.visible_id(row).unwrap().to_owned())
            .collect::<Vec<_>>();
        let unique = ids.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(unique.len(), ids.len());
        assert_eq!(ids[0], "row-inspector-json-node-$");
        assert_eq!(ids[1], "row-inspector-json-node-$/a");
        assert_eq!(ids[2], "row-inspector-json-node-$/a/0");
        assert_eq!(ids[3], "row-inspector-json-node-$/a/1");
        assert_eq!(ids[4], "row-inspector-json-node-$/b");

        let (root, _) = model.row(0).unwrap();
        assert_eq!(root.label, "$");
        assert_eq!(root.leaf_value, "{2}");
        assert_eq!(root.tint, JsonTint::Container);
        let (key, state) = model.row(1).unwrap();
        assert_eq!(key.label, "a");
        assert_eq!(key.leaf_value, "[2]");
        assert_eq!(state.depth, 1);
        assert_eq!(
            state.expanded,
            Some(true),
            "containers start expanded for parity"
        );
        let (leaf, state) = model.row(2).unwrap();
        assert_eq!(leaf.label, "[0]");
        assert_eq!(leaf.leaf_value, "true");
        assert_eq!(leaf.tint, JsonTint::BooleanOrNull);
        assert_eq!(state.depth, 2);
    }

    #[test]
    fn tree_model_expands_and_collapses_without_changing_labels_or_order() {
        let mut model = tree_for(r#"{"z":1,"a":{"b":2}}"#);
        let full = model.visible_len();
        assert_eq!(full, 4);
        model.set_expanded(&json_node_id("$/a"), false);
        assert_eq!(model.visible_len(), 3);
        assert_eq!(model.visible_id(2), Some(json_node_id("$/z").as_str()));
        model.set_expanded(&json_node_id("$/a"), true);
        assert_eq!(model.visible_len(), full);
        assert_eq!(model.visible_id(2), Some(json_node_id("$/a/b").as_str()));
    }

    #[test]
    fn tree_model_is_bounded_for_huge_json() {
        let members = (0..5_000)
            .map(|i| format!("\"k{i}\":{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let model = tree_for(&format!("{{{members}}}"));
        assert_eq!(model.len(), MAX_TREE_NODES);
        assert_eq!(model.visible_len(), MAX_TREE_NODES);
        let last = model.visible_id(MAX_TREE_NODES - 1).unwrap();
        assert_eq!(model.depth(last), Some(1));
        assert!(!model.contains(&json_node_id("$/k4999")));
    }
}
