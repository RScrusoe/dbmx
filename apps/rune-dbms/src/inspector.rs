//! Pure inspector projection from the current bounded grid snapshot.
//!
//! The host owns selection and activation: pass the row index received by the
//! grid's `on_select` / `on_inspect` callback to [`inspect_row`]. The callback
//! should update UI state only; it must not perform an FFI fetch. Keep this
//! model in the retained table session and render it with Rune `SplitView`,
//! `Card`, and selectable text when integrating it into the shell. Values are
//! copied only from the current bounded page; this module does not fetch or edit.

use super::GridState;

#[path = "inspector_value_host.rs"]
pub mod value_host;

#[path = "inspector_json.rs"]
pub mod json;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectorCell {
    pub column_name: String,
    pub data_type: String,
    /// `None` is SQL NULL; textual `"NULL"` remains `Some("NULL")`.
    pub value: Option<String>,
    /// Timestamp-aware text for presentation. Copy uses `value` above.
    pub rendered_value: Option<String>,
    pub truncated: bool,
}

impl InspectorCell {
    /// Parsed presentation tree when this complete value is valid structured JSON.
    /// The raw `value` remains authoritative for copy, filters, edits and export.
    pub fn json_tree(&self) -> Option<json::JsonValue> {
        self.value
            .as_deref()
            .and_then(|value| json::tree_if_eligible(&self.data_type, value, !self.truncated))
    }

    /// Character-count or preview caption matching the row-detail model.
    pub fn caption(&self) -> Option<String> {
        self.value
            .as_deref()
            .and_then(|value| json::character_count_caption(value, self.truncated))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectorRow {
    pub row_index: usize,
    pub row_identity: String,
    pub cells: Vec<InspectorCell>,
}

/// Build a typed, truncation-aware inspector model for one row in the page.
pub fn inspect_row(grid: &GridState, row_index: usize) -> Option<InspectorRow> {
    let row_identity = grid.row_identity_at(row_index)?.to_owned();
    let columns = grid.column_metadata();
    let cells = columns
        .into_iter()
        .enumerate()
        .map(|(column, metadata)| InspectorCell {
            column_name: metadata.name,
            data_type: metadata.data_type,
            value: grid.raw_cell_value(row_index, column).map(str::to_owned),
            rendered_value: grid
                .display_cell_value(row_index, column)
                .map(str::to_owned),
            truncated: grid.cell_is_truncated(row_index, column),
        })
        .collect();
    Some(InspectorRow {
        row_index,
        row_identity,
        cells,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(value: Option<&str>) -> InspectorCell {
        InspectorCell {
            column_name: "payload".into(),
            data_type: "JSON".into(),
            value: value.map(str::to_owned),
            rendered_value: None,
            truncated: false,
        }
    }

    #[test]
    fn presentation_keeps_raw_value_and_distinguishes_sql_null_from_text() {
        let raw = " {\"b\": 2, \"a\": 1} ";
        let json = cell(Some(raw));
        assert!(json.json_tree().is_some());
        assert_eq!(json.value.as_deref(), Some(raw));
        let sql_null = cell(None);
        assert!(sql_null.json_tree().is_none());
        assert_eq!(sql_null.value, None);
        assert_eq!(cell(Some("NULL")).value.as_deref(), Some("NULL"));
    }

    #[test]
    fn captions_use_grapheme_character_count() {
        let value = "🌍".repeat(241);
        assert_eq!(
            cell(Some(value.as_str())).caption().as_deref(),
            Some("241 characters")
        );
    }
}
