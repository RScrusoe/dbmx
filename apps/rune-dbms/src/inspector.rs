//! Pure inspector projection from the current bounded grid snapshot.
//!
//! The host owns selection and activation: pass the row index received by the
//! grid's `on_select` / `on_inspect` callback to [`inspect_row`]. The callback
//! should update UI state only; it must not perform an FFI fetch. Keep this
//! model in the retained table session and render it with Rune `SplitView`,
//! `Card`, and selectable text when integrating it into the shell. Values are
//! copied only from the current bounded page; this module does not fetch or edit.

use super::GridState;
use crate::timestamp_formatter::TimestampKind;
use my_dbms_ffi::ColumnKind;
use rune::El;

#[path = "inspector_value_host.rs"]
pub mod value_host;

#[path = "inspector_json.rs"]
pub mod json;

/// The row inspector shares the tab chrome's enter/exit motion: a restrained
/// bottom-edge reveal under normal motion, and no motion at all under Reduce
/// Motion. These are re-exported so the shell applies one policy to both panels.
#[allow(unused_imports)]
pub use crate::tabs_view::panel_transition as inspector_transition;

/// Canonical clipboard text for one inspector field: JSON is compacted exactly
/// as the cell-details modal does, plain bytes are preserved unchanged.
pub fn canonical_field_text(value: Option<&str>) -> Option<String> {
    let raw = value?;
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(parsed) => Some(serde_json::to_string(&parsed).unwrap_or_else(|_| raw.to_owned())),
        Err(_) => Some(raw.to_owned()),
    }
}

/// Stable shared-element id pairing the clicked grid row with the row inspector.
/// `None` without an addressable source or under Reduce Motion, so a morph only
/// exists for a user open of one specific row — never for a data install.
pub fn row_inspector_morph_key(row_identity: Option<&str>, reduced_motion: bool) -> Option<String> {
    if reduced_motion {
        return None;
    }
    let identity = row_identity?;
    (!identity.is_empty()).then(|| format!("row-inspector-morph:{identity}"))
}

/// Apply the shared-element id to the arriving inspector panel. The critically
/// damped spring keeps the morph a plain position/radius move with no bounce.
#[allow(dead_code)]
pub fn with_row_inspector_morph(el: El, row_identity: Option<&str>, reduced_motion: bool) -> El {
    match row_inspector_morph_key(row_identity, reduced_motion) {
        Some(key) => el.matched(key).motion(crate::tabs_view::PANEL_SPRING),
        None => el,
    }
}

/// Apply the same id to the departing grid row. Only the row whose identity is
/// currently inspected receives it, so scrolling, filtering and page installs
/// never carry a morph key.
#[allow(dead_code)]
pub fn with_source_row_morph(
    el: El,
    row_identity: &str,
    active_identity: Option<&str>,
    reduced_motion: bool,
) -> El {
    if active_identity == Some(row_identity) {
        with_row_inspector_morph(el, Some(row_identity), reduced_motion)
    } else {
        el
    }
}

/// Kind-aware presentation hint for an inspector value. Mirrors Swift's
/// `RowDetailFieldTint` (boolean polarity) plus its monospaced-digit rule for
/// numeric columns. Derived from the column's typed `ColumnKind`, never from
/// display text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InspectorValueStyle {
    #[default]
    Plain,
    /// Boolean true: render the positive tint dot.
    BooleanTrue,
    /// Boolean false: render the negative tint dot.
    BooleanFalse,
    /// Numeric value: render with monospaced digits, no tint dot.
    Numeric,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectorCell {
    pub column_name: String,
    pub data_type: String,
    /// `None` is SQL NULL; textual `"NULL"` remains `Some("NULL")`.
    pub value: Option<String>,
    /// Timestamp-aware text for presentation. Copy uses `value` above.
    pub rendered_value: Option<String>,
    pub truncated: bool,
    /// True when the column's `information_schema.column_key` is `"PRI"`.
    pub is_primary_key: bool,
    /// Boolean tint polarity or numeric monospaced-digit hint.
    pub value_style: InspectorValueStyle,
    /// Display-mode label (`UTC`, `Local`, `Relative`) for a rewritten datetime.
    /// `None` for non-datetime columns or values that were not rewritten.
    pub mode_label: Option<String>,
    /// Canonical raw value shown under a rewritten datetime as the "DB" line.
    /// `None` when the raw value equals the rendered value or the cell is NULL.
    pub secondary_text: Option<String>,
    /// Parsed JSON tree computed once in [`inspect_row`] so hosts avoid reparsing
    /// on every view rebuild. Use [`InspectorCell::json_tree`] for a fresh parse.
    pub cached_json_tree: Option<json::JsonValue>,
    /// Character-count caption computed once in [`inspect_row`].
    pub cached_caption: Option<String>,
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

    /// Rebuild derived presentation caches after a test or caller mutates the
    /// raw value. Production builds cells through `inspect_row`, which already
    /// computes both caches once.
    pub fn refresh_caches(&mut self) {
        self.cached_json_tree = self.json_tree();
        self.cached_caption = self.caption();
    }
}

/// Resolve the boolean/number presentation hint from the typed column kind.
fn value_style(kind: ColumnKind, value: Option<&str>) -> InspectorValueStyle {
    match kind {
        ColumnKind::Boolean => match value {
            Some("1") => InspectorValueStyle::BooleanTrue,
            Some("0") => InspectorValueStyle::BooleanFalse,
            _ => InspectorValueStyle::Plain,
        },
        ColumnKind::SignedInteger
        | ColumnKind::UnsignedInteger
        | ColumnKind::FloatingPoint
        | ColumnKind::Decimal => InspectorValueStyle::Numeric,
        _ => InspectorValueStyle::Plain,
    }
}

/// Return the canonical raw line and mode label for a datetime whose display
/// mode rewrote its text, matching Swift's `secondaryText` / `timestampModeLabel`.
fn timestamp_presentation(
    data_type: &str,
    value: Option<&str>,
    rendered: Option<&str>,
) -> (Option<String>, Option<String>) {
    if TimestampKind::from_mysql_type(data_type).is_none() {
        return (None, None);
    }
    let (raw, rendered) = match (value, rendered) {
        (Some(raw), Some(rendered)) if raw != rendered => (raw, rendered),
        _ => return (None, None),
    };
    (Some(raw.to_owned()), Some(infer_mode_label(rendered)))
}

/// Best-effort label derived from the shape of the rewritten text. The grid
/// projection does not retain the effective per-column display mode, so infer
/// it from the formatter's stable output instead of guessing from settings.
fn infer_mode_label(rendered: &str) -> String {
    if rendered.starts_with("in ") || rendered.ends_with(" ago") {
        "Relative".to_owned()
    } else if rendered.ends_with('Z') {
        "UTC".to_owned()
    } else if rendered
        .rsplit_once('T')
        .and_then(|(_, time)| time.rfind(|c| c == '+' || c == '-'))
        .is_some()
    {
        "Local".to_owned()
    } else {
        "Display".to_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectorRow {
    pub row_index: usize,
    pub row_identity: String,
    pub cells: Vec<InspectorCell>,
}

impl InspectorRow {
    /// Display text of the first primary-key cell, or `None` when the row has
    /// no primary key. SQL NULL shows as "NULL" so the header still identifies
    /// the row.
    pub fn primary_key_value(&self) -> Option<&str> {
        self.cells
            .iter()
            .find(|cell| cell.is_primary_key)
            .map(|cell| {
                cell.value
                    .as_deref()
                    .or(cell.rendered_value.as_deref())
                    .unwrap_or("NULL")
            })
    }
}

/// Marker for a value that is not ordinary text: SQL NULL and the empty
/// string must never look alike. `None` means the value is normal.
pub fn missing_value_label(value: Option<&str>) -> Option<&'static str> {
    match value {
        None => Some("NULL"),
        Some("") => Some("\"\""),
        Some(_) => None,
    }
}

/// The row-inspector filter matches a field's column name or its displayed
/// value, case-insensitively. An empty needle matches everything.
pub fn matches_filter(cell: &InspectorCell, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle = needle.to_lowercase();
    cell.column_name.to_lowercase().contains(&needle)
        || cell
            .value
            .as_deref()
            .is_some_and(|value| value.to_lowercase().contains(&needle))
        || cell
            .rendered_value
            .as_deref()
            .is_some_and(|value| value.to_lowercase().contains(&needle))
}

/// Build a typed, truncation-aware inspector model for one row in the page.
pub fn inspect_row(grid: &GridState, row_index: usize) -> Option<InspectorRow> {
    let row_identity = grid.row_identity_at(row_index)?.to_owned();
    let columns = grid.column_metadata();
    let cells = columns
        .into_iter()
        .enumerate()
        .map(|(column, metadata)| {
            let value = grid.raw_cell_value(row_index, column).map(str::to_owned);
            let rendered_value = grid
                .display_cell_value(row_index, column)
                .map(str::to_owned);
            let is_primary_key = metadata.column_key == "PRI";
            let value_style = value_style(grid.columns[column].kind, value.as_deref());
            let (secondary_text, mode_label) = timestamp_presentation(
                &metadata.data_type,
                value.as_deref(),
                rendered_value.as_deref(),
            );
            let truncated = grid.cell_is_truncated(row_index, column);
            let mut cell = InspectorCell {
                column_name: metadata.name,
                data_type: metadata.data_type,
                value,
                rendered_value,
                truncated,
                is_primary_key,
                value_style,
                mode_label,
                secondary_text,
                cached_json_tree: None,
                cached_caption: None,
            };
            cell.cached_json_tree = cell.json_tree();
            cell.cached_caption = cell.caption();
            cell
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
    use crate::grid::prepare_page_with_timestamps;
    use crate::settings::TimestampDisplayMode;
    use my_dbms_ffi::{ColumnChunk, TableColumnRecord, TablePageRecord};

    fn cell(value: Option<&str>) -> InspectorCell {
        let mut cell = InspectorCell {
            column_name: "payload".into(),
            data_type: "JSON".into(),
            value: value.map(str::to_owned),
            rendered_value: None,
            truncated: false,
            is_primary_key: false,
            value_style: InspectorValueStyle::Plain,
            mode_label: None,
            secondary_text: None,
            cached_json_tree: None,
            cached_caption: None,
        };
        cell.cached_json_tree = cell.json_tree();
        cell.cached_caption = cell.caption();
        cell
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
    fn null_and_empty_string_have_distinct_labels() {
        assert_eq!(missing_value_label(None), Some("NULL"));
        assert_eq!(missing_value_label(Some("")), Some("\"\""));
        assert_eq!(
            missing_value_label(Some("NULL")),
            None,
            "literal text stays text"
        );
        assert_eq!(missing_value_label(Some("x")), None);
    }

    #[test]
    fn inspector_filter_matches_values() {
        let mut sample = cell(Some("Invoice Created"));
        sample.column_name = "event".into();
        assert!(
            matches_filter(&sample, ""),
            "empty filter keeps every field"
        );
        assert!(matches_filter(&sample, "EVENT"), "column names match");
        assert!(matches_filter(&sample, "created"), "values match");
        assert!(matches_filter(&sample, "invoice"), "case-insensitive");
        assert!(!matches_filter(&sample, "payment"));
        sample.rendered_value = Some("2026-01-18".into());
        assert!(matches_filter(&sample, "2026"), "rendered values match");

        let null = cell(None);
        assert!(
            matches_filter(&null, "payload"),
            "a NULL field matches by name"
        );
        assert!(!matches_filter(&null, "anything"));
    }

    #[test]
    fn primary_key_value_uses_the_first_primary_key_cell() {
        let grid = grid_from(
            vec![column("id", "bigint", "PRI"), column("note", "text", "")],
            vec![
                chunk(ColumnKind::SignedInteger, vec![7], vec![]),
                chunk(ColumnKind::Text, vec![], vec!["hi".into()]),
            ],
            1,
            TimestampDisplayMode::Raw,
        );
        let row = inspect_row(&grid, 0).unwrap();
        assert_eq!(row.primary_key_value(), Some("7"));

        let no_pk = grid_from(
            vec![column("note", "text", "")],
            vec![chunk(ColumnKind::Text, vec![], vec!["hi".into()])],
            1,
            TimestampDisplayMode::Raw,
        );
        assert_eq!(inspect_row(&no_pk, 0).unwrap().primary_key_value(), None);
    }

    #[test]
    fn captions_use_grapheme_character_count() {
        let value = "🌍".repeat(241);
        assert_eq!(
            cell(Some(value.as_str())).caption().as_deref(),
            Some("241 characters")
        );
    }

    #[test]
    fn cached_json_tree_and_caption_match_fresh_computation() {
        let grid = grid_from(
            vec![column("payload", "JSON", ""), column("note", "text", "")],
            vec![
                chunk(ColumnKind::Text, vec![], vec![r#"{"b":2,"a":1}"#.into()]),
                chunk(ColumnKind::Text, vec![], vec!["🌍".repeat(241)]),
            ],
            1,
            TimestampDisplayMode::Raw,
        );
        let row = inspect_row(&grid, 0).unwrap();

        let json_cell = &row.cells[0];
        assert!(json_cell.cached_json_tree.is_some());
        assert_eq!(json_cell.cached_json_tree, json_cell.json_tree());
        assert_eq!(json_cell.cached_caption, json_cell.caption());

        let long_cell = &row.cells[1];
        assert_eq!(long_cell.cached_caption.as_deref(), Some("241 characters"));
        assert_eq!(long_cell.cached_json_tree, long_cell.json_tree());
        assert_eq!(long_cell.cached_caption, long_cell.caption());
    }

    fn column(name: &str, data_type: &str, key: &str) -> TableColumnRecord {
        TableColumnRecord {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            column_key: key.into(),
            is_auto_increment: false,
        }
    }

    fn chunk(kind: ColumnKind, ints: Vec<i64>, strings: Vec<String>) -> ColumnChunk {
        ColumnChunk {
            kind,
            null_bitmap: vec![],
            int64_values: ints,
            float64_values: vec![],
            string_values: strings,
            binary_values: vec![],
            truncated_bitmap: vec![],
        }
    }

    fn grid_from(
        columns: Vec<TableColumnRecord>,
        chunks: Vec<ColumnChunk>,
        row_count: u32,
        mode: TimestampDisplayMode,
    ) -> GridState {
        let column_count = chunks.len() as u32;
        let page = TablePageRecord {
            columns: Some(columns),
            column_chunks: chunks,
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count,
            column_count,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared =
            prepare_page_with_timestamps("profile/db/table", &page, None, mode, 0).unwrap();
        let mut grid = GridState::default();
        grid.install_page(prepared);
        grid
    }

    #[test]
    fn pk_flag_follows_column_key() {
        let grid = grid_from(
            vec![column("id", "bigint", "PRI"), column("note", "text", "")],
            vec![
                chunk(ColumnKind::SignedInteger, vec![1], vec![]),
                chunk(ColumnKind::Text, vec![], vec!["hello".into()]),
            ],
            1,
            TimestampDisplayMode::Raw,
        );
        let row = inspect_row(&grid, 0).unwrap();
        assert!(row.cells[0].is_primary_key);
        assert!(!row.cells[1].is_primary_key);
    }

    #[test]
    fn boolean_and_number_value_style_is_set() {
        let grid = grid_from(
            vec![
                column("yes", "tinyint(1)", ""),
                column("no", "tinyint(1)", ""),
                column("count", "bigint", ""),
                column("price", "decimal(10,2)", ""),
                column("note", "varchar(20)", ""),
            ],
            vec![
                chunk(ColumnKind::Boolean, vec![1], vec![]),
                chunk(ColumnKind::Boolean, vec![0], vec![]),
                chunk(ColumnKind::SignedInteger, vec![42], vec![]),
                chunk(ColumnKind::Decimal, vec![], vec!["9.99".into()]),
                chunk(ColumnKind::Text, vec![], vec!["hi".into()]),
            ],
            1,
            TimestampDisplayMode::Raw,
        );
        let row = inspect_row(&grid, 0).unwrap();
        assert_eq!(row.cells[0].value_style, InspectorValueStyle::BooleanTrue);
        assert_eq!(row.cells[1].value_style, InspectorValueStyle::BooleanFalse);
        assert_eq!(row.cells[2].value_style, InspectorValueStyle::Numeric);
        assert_eq!(row.cells[3].value_style, InspectorValueStyle::Numeric);
        assert_eq!(row.cells[4].value_style, InspectorValueStyle::Plain);
    }

    #[test]
    fn secondary_raw_line_only_for_rewritten_datetimes() {
        let rewritten = grid_from(
            vec![column("created", "datetime", "")],
            vec![chunk(
                ColumnKind::DateTime,
                vec![],
                vec!["2024-01-02 03:04:05".into()],
            )],
            1,
            TimestampDisplayMode::Utc,
        );
        let cell = &inspect_row(&rewritten, 0).unwrap().cells[0];
        assert_eq!(cell.rendered_value.as_deref(), Some("2024-01-02T03:04:05Z"));
        assert_eq!(cell.secondary_text.as_deref(), Some("2024-01-02 03:04:05"));

        let unrewritten = grid_from(
            vec![column("created", "datetime", "")],
            vec![chunk(
                ColumnKind::DateTime,
                vec![],
                vec!["2024-01-02 03:04:05".into()],
            )],
            1,
            TimestampDisplayMode::Raw,
        );
        let cell = &inspect_row(&unrewritten, 0).unwrap().cells[0];
        assert_eq!(cell.rendered_value.as_deref(), Some("2024-01-02 03:04:05"));
        assert!(cell.secondary_text.is_none());

        // A non-datetime column whose text differs from raw still has no DB line.
        assert_eq!(
            timestamp_presentation("text", Some("raw"), Some("raw …")),
            (None, None)
        );
    }

    #[test]
    fn mode_label_only_for_datetime_columns() {
        let grid = grid_from(
            vec![
                column("created", "datetime", ""),
                column("amount", "bigint", ""),
            ],
            vec![
                chunk(
                    ColumnKind::DateTime,
                    vec![],
                    vec!["2024-01-02 03:04:05".into()],
                ),
                chunk(ColumnKind::SignedInteger, vec![42], vec![]),
            ],
            1,
            TimestampDisplayMode::Utc,
        );
        let row = inspect_row(&grid, 0).unwrap();
        assert_eq!(row.cells[0].mode_label.as_deref(), Some("UTC"));
        assert!(row.cells[1].mode_label.is_none());
    }

    #[test]
    fn invalid_json_keeps_exact_plain_bytes_for_selection() {
        for raw in ["{not json", "plain   text", "{\"broken\":", ""] {
            assert_eq!(canonical_field_text(Some(raw)).as_deref(), Some(raw));
        }
        assert_eq!(canonical_field_text(None), None);
        assert_eq!(
            canonical_field_text(Some(" { \"b\" : 2 } ")).as_deref(),
            Some("{\"b\":2}")
        );
    }

    #[test]
    fn inspector_motion_policy_is_static_under_reduced_motion() {
        use rune::Transition;
        let normal = inspector_transition(false);
        assert_eq!(normal, crate::tabs_view::panel_transition(false));
        assert!(normal.insertion.reveal.is_some());
        assert_eq!(inspector_transition(true), Transition::none());
        assert_eq!(inspector_transition(true).springs, rune::SpringPair::NONE);
    }

    #[test]
    fn inspector_row_morph_key_is_stable_and_absent_under_reduced_motion() {
        let identity = "profile/db/table:row:abc123";
        assert_eq!(
            row_inspector_morph_key(Some(identity), false).as_deref(),
            Some("row-inspector-morph:profile/db/table:row:abc123")
        );
        assert_eq!(
            row_inspector_morph_key(Some(identity), false),
            row_inspector_morph_key(Some(identity), false),
            "the same row always yields the same key"
        );
        assert_ne!(
            row_inspector_morph_key(Some("a"), false),
            row_inspector_morph_key(Some("b"), false)
        );
        assert_eq!(row_inspector_morph_key(Some(identity), true), None);
        assert_eq!(row_inspector_morph_key(None, false), None);
        assert_eq!(row_inspector_morph_key(Some(""), false), None);
        assert_eq!(crate::tabs_view::PANEL_SPRING.bounce, 0.0);
    }
}
