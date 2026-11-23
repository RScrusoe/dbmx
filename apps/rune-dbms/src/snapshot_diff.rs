//! Visual-only comparison of consecutive bounded table pages.
//!
//! The owner should compare newly fetched pages away from the UI thread and
//! call [`DiffBaseline::install_prepared`] to advance the retained baseline.
//! It advances even when request/context changed, just as the Swift view model
//! does. Clear it when a view is discarded or an explicit UI reset occurs.
//! Never use this result for exports or edits.

use my_dbms_ffi::{ColumnKind, TableBrowseInput, TableColumnRecord, TablePageRecord};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum RawCell {
    Null,
    Boolean(bool),
    SignedInteger(i64),
    UnsignedInteger(u64),
    FloatingPoint(f64),
    Decimal(String),
    Text(String, bool),
    Bytes(Vec<u8>, bool),
    Date(String),
    DateTime(String),
    Time(String),
    Json(String, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DiffCell {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotDiff {
    /// Current-page indices of rows absent from the previous page.
    pub added_rows: Vec<usize>,
    /// Cells whose typed raw values changed.
    pub changed_cells: Vec<DiffCell>,
    /// O(1) membership for cell rendering.
    pub changed_cell_set: HashSet<DiffCell>,
}

impl SnapshotDiff {
    fn new(added_rows: Vec<usize>, changed_cells: Vec<DiffCell>) -> Self {
        let changed_cell_set = changed_cells.iter().copied().collect();
        Self {
            added_rows,
            changed_cells,
            changed_cell_set,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffPage {
    /// Stable tab/profile/database/table identity. A table name alone is not enough.
    context: String,
    request: TableBrowseInput,
    columns: Vec<TableColumnRecord>,
    rows: Vec<Vec<RawCell>>,
}

impl DiffPage {
    /// Converts the typed, bounded FFI page. Missing metadata, malformed
    /// chunks, or inconsistent row shapes disable highlighting safely. Supply
    /// the retained grid schema when `page.columns` is absent; pages normally
    /// omit it after the schema generation has been cached.
    pub fn from_record(
        context: impl Into<String>,
        request: TableBrowseInput,
        cached_columns: &[TableColumnRecord],
        page: &TablePageRecord,
    ) -> Option<Self> {
        let columns = page.columns.as_deref().unwrap_or(cached_columns).to_vec();
        let row_count = page.row_count as usize;
        let requested_size = match request.page_size {
            my_dbms_ffi::BrowsePageSize::TwentyFive => 25,
            my_dbms_ffi::BrowsePageSize::Fifty => 50,
            my_dbms_ffi::BrowsePageSize::OneHundred => 100,
            my_dbms_ffi::BrowsePageSize::TwoHundred => 200,
        };
        if columns.len() != page.column_count as usize
            || page.column_chunks.len() != columns.len()
            || page.column_count as usize != columns.len()
            || page.offset != request.offset
            || page.page_size as usize != requested_size
            || row_count > requested_size
        {
            return None;
        }
        let mut rows = vec![Vec::with_capacity(columns.len()); row_count];
        for chunk in &page.column_chunks {
            if chunk.null_bitmap.len() < row_count.div_ceil(8) {
                return None;
            }
            let non_null_count = (0..row_count)
                .filter(|&row| !bit(&chunk.null_bitmap, row))
                .count();
            if matches!(
                chunk.kind,
                ColumnKind::Text | ColumnKind::Json | ColumnKind::Bytes
            ) && chunk.truncated_bitmap.len() < non_null_count.div_ceil(8)
            {
                return None;
            }
            for (row, cells) in rows.iter_mut().enumerate() {
                let null = bit(&chunk.null_bitmap, row);
                let slot = (0..row)
                    .filter(|&prior| !bit(&chunk.null_bitmap, prior))
                    .count();
                if null || chunk.kind == ColumnKind::Null {
                    cells.push(RawCell::Null);
                    continue;
                }
                let truncated = bit(&chunk.truncated_bitmap, slot);
                let cell = match chunk.kind {
                    ColumnKind::Null => RawCell::Null,
                    ColumnKind::Boolean => RawCell::Boolean(*chunk.int64_values.get(slot)? != 0),
                    ColumnKind::SignedInteger => {
                        RawCell::SignedInteger(*chunk.int64_values.get(slot)?)
                    }
                    ColumnKind::UnsignedInteger => {
                        RawCell::UnsignedInteger(*chunk.int64_values.get(slot)? as u64)
                    }
                    ColumnKind::FloatingPoint => {
                        RawCell::FloatingPoint(*chunk.float64_values.get(slot)?)
                    }
                    ColumnKind::Decimal => RawCell::Decimal(chunk.string_values.get(slot)?.clone()),
                    ColumnKind::Text => {
                        RawCell::Text(chunk.string_values.get(slot)?.clone(), truncated)
                    }
                    ColumnKind::Bytes => {
                        RawCell::Bytes(chunk.binary_values.get(slot)?.clone(), truncated)
                    }
                    ColumnKind::Date => RawCell::Date(chunk.string_values.get(slot)?.clone()),
                    ColumnKind::DateTime => {
                        RawCell::DateTime(chunk.string_values.get(slot)?.clone())
                    }
                    ColumnKind::Time => RawCell::Time(chunk.string_values.get(slot)?.clone()),
                    ColumnKind::Json => {
                        RawCell::Json(chunk.string_values.get(slot)?.clone(), truncated)
                    }
                };
                cells.push(cell);
            }
        }
        if rows.iter().any(|row| row.len() != columns.len()) {
            return None;
        }
        Some(Self {
            context: context.into(),
            request,
            columns,
            rows,
        })
    }
}

fn bit(bitmap: &[u8], index: usize) -> bool {
    bitmap
        .get(index / 8)
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

/// Compares only pages with the same tab/table context and complete browse
/// request (offset, size, filters, sort, and fallback sort).
pub fn diff(previous: &DiffPage, current: &DiffPage) -> Option<SnapshotDiff> {
    if previous.request != current.request {
        return None;
    }
    compare_identity(previous, current)
}

/// Compares the retained page with a refreshed or filter-applied page. Those
/// pages legitimately carry a different browse request, so request equality is
/// not required; the table context and column schema still must match. Rows
/// are paired by primary key, so a genuinely different row set produces added
/// rows rather than a wall of changed-cell noise.
pub fn diff_across_requests(previous: &DiffPage, current: &DiffPage) -> Option<SnapshotDiff> {
    if previous.context != current.context
        || previous.columns.len() != current.columns.len()
        || previous
            .columns
            .iter()
            .zip(current.columns.iter())
            .any(|(old, new)| {
                old.name != new.name
                    || old.data_type != new.data_type
                    || old.column_key != new.column_key
            })
    {
        return None;
    }
    if previous.request == current.request {
        return diff(previous, current);
    }
    compare_identity(previous, current)
}

fn compare_identity(previous: &DiffPage, current: &DiffPage) -> Option<SnapshotDiff> {
    if previous.context != current.context {
        return None;
    }
    let primary_keys: Vec<_> = current
        .columns
        .iter()
        .enumerate()
        .filter_map(|(index, col)| (col.column_key == "PRI").then_some(index))
        .collect();
    if primary_keys.is_empty() {
        return None;
    }
    if current
        .rows
        .iter()
        .any(|row| row.len() != current.columns.len())
    {
        return None;
    }

    // Pages are bounded to at most 200 rows. A reverse linear lookup preserves
    // Swift dictionary's last-duplicate-wins behavior while retaining IEEE
    // floating-point equality (including NaN != NaN) without a false Eq impl.
    let mut old = Vec::<(Vec<RawCell>, usize)>::with_capacity(previous.rows.len());
    for (index, row) in previous
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.len() == current.columns.len())
    {
        old.push((
            primary_keys.iter().map(|&key| row[key].clone()).collect(),
            index,
        ));
    }
    let mut added = Vec::new();
    let mut changed = Vec::new();
    for (row_index, row) in current.rows.iter().enumerate() {
        let key: Vec<_> = primary_keys
            .iter()
            .map(|&index| row[index].clone())
            .collect();
        let Some((_, old_index)) = old.iter().rev().find(|(old_key, _)| *old_key == key) else {
            added.push(row_index);
            continue;
        };
        for column in 0..current.columns.len() {
            if previous.rows[*old_index][column] != row[column] {
                changed.push(DiffCell {
                    row: row_index,
                    column,
                });
            }
        }
    }
    Some(SnapshotDiff::new(added, changed))
}

/// Owns the previous fetched page and current visual highlight for one UI
/// context. `controls_changed` clears the visible highlight synchronously but
/// keeps the baseline, as Swift does; `install` advances it on every fresh
/// page. `clear` resets both for teardown or discarded view state.
#[derive(Default)]
pub struct DiffBaseline {
    previous: Option<Arc<DiffPage>>,
    visible: Option<Arc<SnapshotDiff>>,
}

impl DiffBaseline {
    #[cfg(test)]
    pub fn install(&mut self, page: DiffPage) -> Option<Arc<SnapshotDiff>> {
        self.visible = self
            .previous
            .as_ref()
            .and_then(|previous| diff(previous, &page))
            .map(Arc::new);
        self.previous = Some(Arc::new(page));
        self.visible.clone()
    }

    /// Returns a cheap immutable reference for a background comparison.
    pub fn comparison_baseline(&self) -> Option<Arc<DiffPage>> {
        self.previous.clone()
    }

    /// Installs a background-computed page comparison without doing page work
    /// on the caller. If another page replaced the captured baseline meanwhile,
    /// the stale comparison is discarded while the fresh page still advances it.
    pub fn install_prepared(
        &mut self,
        page: Arc<DiffPage>,
        compared_to: Option<Arc<DiffPage>>,
        visible: Option<Arc<SnapshotDiff>>,
    ) -> Option<Arc<SnapshotDiff>> {
        let baseline_matches = match (&self.previous, &compared_to) {
            (None, None) => true,
            (Some(current), Some(expected)) => Arc::ptr_eq(current, expected),
            _ => false,
        };
        self.visible = if baseline_matches { visible } else { None };
        self.previous = Some(page);
        self.visible.clone()
    }

    #[cfg(test)]
    pub fn visible(&self) -> Option<&SnapshotDiff> {
        self.visible.as_deref()
    }

    /// Call as soon as applied page/sort/filter/context controls change.
    /// The next installed page will still compare with the last fetched page;
    /// mismatched request/context simply yields no highlight and advances it.
    pub fn controls_changed(&mut self) {
        self.visible = None;
    }

    #[cfg(test)]
    pub fn clear(&mut self) {
        self.previous = None;
        self.visible = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{BrowsePageSize, TableSortDirection, TableSortInput};

    fn columns() -> Vec<TableColumnRecord> {
        vec![
            TableColumnRecord {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "value".into(),
                data_type: "TEXT".into(),
                nullable: true,
                column_key: "".into(),
                is_auto_increment: false,
            },
        ]
    }
    fn page(context: &str, rows: Vec<Vec<RawCell>>) -> DiffPage {
        DiffPage {
            context: context.into(),
            request: TableBrowseInput {
                offset: 0,
                page_size: BrowsePageSize::TwentyFive,
                sort: None,
                filters: vec![],
                default_sort: None,
            },
            columns: columns(),
            rows,
        }
    }
    fn row(id: i64, value: RawCell) -> Vec<RawCell> {
        vec![RawCell::SignedInteger(id), value]
    }

    #[test]
    fn marks_insertions_changes_and_ignores_deletions_and_row_order() {
        let old = page(
            "tab/profile/db/table",
            vec![
                row(1, RawCell::Null),
                row(2, RawCell::Text("old".into(), false)),
            ],
        );
        let new = page(
            "tab/profile/db/table",
            vec![
                row(2, RawCell::Text("new".into(), false)),
                row(3, RawCell::Null),
            ],
        );
        let d = diff(&old, &new).unwrap();
        assert_eq!(d.added_rows, vec![1]);
        assert_eq!(d.changed_cells, vec![DiffCell { row: 0, column: 1 }]);
        assert_eq!(
            d.changed_cell_set,
            d.changed_cells.iter().copied().collect()
        );
    }

    #[test]
    fn primary_key_and_schema_changes_match_swift_row_classification() {
        let old = page("x", vec![row(1, RawCell::Text("old".into(), false))]);
        let changed_key = page("x", vec![row(9, RawCell::Text("old".into(), false))]);
        assert_eq!(diff(&old, &changed_key).unwrap().added_rows, vec![0]);

        let mut changed_schema = page(
            "x",
            vec![vec![
                RawCell::SignedInteger(1),
                RawCell::Text("old".into(), false),
                RawCell::Null,
            ]],
        );
        changed_schema.columns.push(TableColumnRecord {
            name: "extra".into(),
            data_type: "TEXT".into(),
            nullable: true,
            column_key: "".into(),
            is_auto_increment: false,
        });
        let changed = diff(&old, &changed_schema).unwrap();
        assert_eq!(changed.added_rows, vec![0]);
        assert!(changed.changed_cells.is_empty());
    }

    #[test]
    fn identical_pages_produce_an_empty_highlight_set() {
        let same = page("x", vec![row(1, RawCell::Null)]);
        let d = diff(&same, &same).unwrap();
        assert!(d.added_rows.is_empty());
        assert!(d.changed_cells.is_empty());
        assert!(d.changed_cell_set.is_empty());
    }

    #[test]
    fn filter_and_offset_changes_still_highlight_by_stable_row_identity() {
        let old = page("ctx", vec![row(1, RawCell::Text("old".into(), false))]);
        let mut new = page(
            "ctx",
            vec![
                row(1, RawCell::Text("new".into(), false)),
                row(2, RawCell::Null),
            ],
        );
        new.request.filters.push(my_dbms_ffi::TableFilterInput {
            column: "value".into(),
            operator: my_dbms_ffi::TableFilterOperator::Contains,
            value: Some("new".into()),
            second_value: None,
        });
        new.request.offset = 25;
        assert!(
            diff(&old, &new).is_none(),
            "strict diff still honors request"
        );
        let across = diff_across_requests(&old, &new).unwrap();
        assert_eq!(across.added_rows, vec![1]);
        assert_eq!(across.changed_cells, vec![DiffCell { row: 0, column: 1 }]);

        let mut other_table = new.clone();
        other_table.context = "other".into();
        assert!(diff_across_requests(&old, &other_table).is_none());
        other_table.context = "ctx".into();
        other_table.columns[1].data_type = "BLOB".into();
        assert!(
            diff_across_requests(&old, &other_table).is_none(),
            "a changed schema must not produce false-positive highlights"
        );
    }

    #[test]
    fn pkless_composite_null_and_truncated_values_match_swift_semantics() {
        let mut a = page("x", vec![row(1, RawCell::Text("preview".into(), true))]);
        let b = page("x", vec![row(1, RawCell::Text("preview".into(), false))]);
        assert_eq!(
            diff(&a, &b).unwrap().changed_cells,
            vec![DiffCell { row: 0, column: 1 }]
        );
        a.columns[0].column_key.clear();
        let mut pkless = b.clone();
        pkless.columns[0].column_key.clear();
        assert!(diff(&a, &pkless).is_none());
        let mut composite = page("x", vec![row(1, RawCell::Null)]);
        composite.columns[1].column_key = "PRI".into();
        let mut different_null_key = page(
            "x",
            vec![vec![
                RawCell::SignedInteger(1),
                RawCell::Text("".into(), false),
            ]],
        );
        different_null_key.columns[1].column_key = "PRI".into();
        assert_eq!(
            diff(&composite, &different_null_key).unwrap().added_rows,
            vec![0]
        );
    }

    #[test]
    fn request_and_context_must_match_and_baseline_advances_then_clears() {
        let first = page("one", vec![row(1, RawCell::Null)]);
        let mut other = page("two", vec![row(1, RawCell::Null)]);
        assert!(diff(&first, &other).is_none());
        other.context = "one".into();
        other.request.sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Ascending,
        });
        assert!(diff(&first, &other).is_none());
        let mut base = DiffBaseline::default();
        assert!(base.install(first.clone()).is_none());
        assert!(base.install(other.clone()).is_none());
        assert!(base
            .install(other.clone())
            .unwrap()
            .changed_cells
            .is_empty());
        let mut changed = other.clone();
        changed.rows[0][1] = RawCell::Text("one".into(), false);
        assert_eq!(
            base.install(changed.clone()).unwrap().changed_cells.len(),
            1
        );
        base.controls_changed();
        assert!(base.visible().is_none());
        changed.rows[0][1] = RawCell::Text("two".into(), false);
        assert_eq!(base.install(changed).unwrap().changed_cells.len(), 1);
        base.clear();
        assert!(base.visible().is_none());
        assert!(base.install(first).is_none());
    }

    #[test]
    fn prepared_install_discards_comparison_from_a_replaced_baseline() {
        let first = Arc::new(page("one", vec![row(1, RawCell::Null)]));
        let mut baseline = DiffBaseline::default();
        assert!(baseline
            .install_prepared(first.clone(), None, None)
            .is_none());

        let captured = baseline.comparison_baseline().unwrap();
        let second = Arc::new(page(
            "one",
            vec![row(1, RawCell::Text("second".into(), false))],
        ));
        let second_diff = diff(&captured, &second).map(Arc::new);
        assert_eq!(
            baseline.install_prepared(second.clone(), Some(captured.clone()), second_diff),
            Some(Arc::new(SnapshotDiff::new(
                vec![],
                vec![DiffCell { row: 0, column: 1 }]
            )))
        );

        let late = Arc::new(page(
            "one",
            vec![row(1, RawCell::Text("late".into(), false))],
        ));
        let late_diff = diff(&captured, &late).map(Arc::new);
        assert!(baseline
            .install_prepared(late, Some(captured), late_diff)
            .is_none());
    }

    #[test]
    fn malformed_or_missing_preview_inputs_are_rejected_by_adapter() {
        let record = TablePageRecord {
            columns: Some(columns()),
            column_chunks: vec![],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 2,
            schema_generation: 1,
            effective_sort: None,
        };
        assert!(DiffPage::from_record(
            "ctx",
            TableBrowseInput {
                offset: 0,
                page_size: BrowsePageSize::TwentyFive,
                sort: None,
                filters: vec![],
                default_sort: None
            },
            &columns(),
            &record
        )
        .is_none());
    }

    #[test]
    fn adapter_preserves_null_empty_and_truncated_raw_values() {
        use my_dbms_ffi::ColumnChunk;
        let record = TablePageRecord {
            columns: None,
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::SignedInteger,
                    null_bitmap: vec![0],
                    int64_values: vec![1, 2],
                    float64_values: vec![],
                    string_values: vec![],
                    binary_values: vec![],
                    truncated_bitmap: vec![],
                },
                ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: vec![0b10],
                    int64_values: vec![],
                    float64_values: vec![],
                    string_values: vec!["".into()],
                    binary_values: vec![],
                    truncated_bitmap: vec![1],
                },
            ],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 2,
            column_count: 2,
            schema_generation: 1,
            effective_sort: None,
        };
        let request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            sort: None,
            filters: vec![],
            default_sort: None,
        };
        let decoded = DiffPage::from_record("ctx", request, &columns(), &record).unwrap();
        assert_eq!(decoded.rows[0], row(1, RawCell::Text("".into(), true)));
        assert_eq!(decoded.rows[1], row(2, RawCell::Null));
    }
}
