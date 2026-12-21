//! Rune `Table` adapter for one bounded FFI browse page.
//!
//! This module never fetches data. The owner of the application state implements
//! [`GridStateAccess`], keeps each table's `GridState` in its retained UI session,
//! calls [`prepare_page`] on a worker after a typed FFI result, installs the
//! prepared projection in [`GridState`] on the UI thread, and passes its async
//! sort request through [`build`]. The page is the only row set held here.
//!
//! Rows with primary-key metadata use an opaque hash of typed key values and table
//! identity, so selection survives sorting and page changes without putting
//! database values in element keys. Without a primary key, identity uses the
//! bounded page offset and row ordinal; this is stable only for that page snapshot.
//! The adapter exposes safe selected-row CSV/typed JSON through the corresponding
//! [`GridState`] export methods and a bounded typed inspector through [`inspector::inspect_row`]. To wire copy
//! in the shell, call `state.grid.selected_rows_csv()` from a toolbar/menu action,
//! pass successful text to Rune's `tx.copy(csv)`, and surface `ExportError` as
//! safe UI feedback. Serialization is pure and never touches the OS clipboard.
//! `build_with_actions` callbacks receive current bounded-page row indices; retain
//! inspector identity with the table session and keep database fetches out of event
//! callbacks. Diff highlighting is visual-only; sort scope is selected in the
//! browse toolbar before using a column header. Current-page find is bounded to
//! the installed page.
//! No embedded AppKit surface is assumed.
//!
//! SQL NULL is an empty CSV field, literal `NULL` remains text, and any
//! selected truncated preview rejects the entire export. The visual ` …` suffix
//! never enters the export input. For a table without a
//! primary key, clear selection when replacing a page with a fresh result snapshot:
//! its fallback identity is positional because cell contents are never row keys.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use crate::local_page_sort::{self, CellValue, Direction};
use crate::snapshot_diff::SnapshotDiff;
use crate::timestamp_formatter::TimestampKind;
use my_dbms_ffi::{
    ColumnChunk, ColumnKind, TableColumnRecord, TablePageRecord, TableSortDirection,
};
use rune::{el, text, Align, El, Tx};
use rune_kit::{
    Cell, Menu, MenuEntry, MenuItem, SortDir, Table, TableColumn, TableState, TableStyle,
};

#[path = "grid_cell_menu.rs"]
pub mod cell_menu;

#[path = "clipboard_export.rs"]
mod clipboard_export;
#[path = "grid_find.rs"]
pub mod grid_find;
#[path = "inspector.rs"]
pub mod inspector;
pub use clipboard_export::{
    ExportColumn, ExportError, ExportOptions, TypedExportFormat, TypedExportPage,
};

/// One-shot entrance for the green diff wash. Rune's `Sequence` starts at the first
/// beat, holds the last, and lands immediately under Reduce Motion — no loop, no timer.
static DIFF_WASH_FADE: &[rune::Beat] = &[
    rune::Beat::new(0.0).opacity(0.0),
    rune::Beat::new(0.16).opacity(1.0),
];

/// Solid triangles for the header's sort direction, so ascending and
/// descending read at a glance. The kit's chevrons stay elsewhere.
static SORT_ASCENDING: rune::Icon = rune::Icon {
    name: "dbmx-sort-ascending",
    view: 16.0,
    body: r#"<path d="M8 4.5L12 10.5H4L8 4.5Z" fill="currentColor"/>"#,
};
static SORT_DESCENDING: rune::Icon = rune::Icon {
    name: "dbmx-sort-descending",
    view: 16.0,
    body: r#"<path d="M4 5.5H12L8 11.5L4 5.5Z" fill="currentColor"/>"#,
};

/// The grid's table style: header rules from the shared border token and a
/// selection wash from the grid tokens. Everything else is the kit default.
fn table_style(kit: &rune_kit::Kit) -> TableStyle {
    TableStyle {
        selected: kit.alpha(kit.c.text_accent, crate::theme::grid::SELECTED_ALPHA),
        rule: kit.c.border_weak,
        ..TableStyle::from_kit(kit)
    }
}

/// Same kit, with the table header's sort chevrons replaced by solid
/// triangles. Only the table build sees this copy.
fn sort_glyph_kit(kit: &rune_kit::Kit) -> rune_kit::Kit {
    let mut sorted = kit.clone();
    sorted.glyph.chevron_up = &SORT_ASCENDING;
    sorted.glyph.chevron_down = &SORT_DESCENDING;
    sorted
}

#[derive(Clone, Debug)]
struct GridColumn {
    id: String,
    name: String,
    data_type: String,
    kind: ColumnKind,
    primary_key: bool,
    /// Whether the type is numeric, resolved when the page is decoded so a
    /// frame never lowercases the type string per cell or per column.
    numeric: bool,
    /// Whether the type renders as a date/time, for the default width.
    timestamp_like: bool,
    /// The column half of a cell's element key (`grid-cell-{row}{suffix}`).
    cell_key_suffix: String,
}

#[derive(Clone, Debug)]
struct GridRow {
    id: String,
    /// Display text per cell. Shared (`Arc`) so a cell that needed no
    /// timestamp rewrite is one allocation, not two copies of the same bytes;
    /// `Arc` because a prepared page crosses from its worker to the UI thread.
    values: Vec<Arc<str>>,
    /// Render-only projection of `values` with embedded line breaks flattened.
    /// `None` when the display text is already single-line, so the common case
    /// costs no extra allocation; the exact `values` text is never mutated.
    render_values: Vec<Option<String>>,
    /// Raw database text per cell. `None` is SQL NULL; otherwise it aliases the
    /// matching `values` allocation whenever display and raw text are equal.
    raw_values: Vec<Option<Arc<str>>>,
    truncated: Vec<bool>,
    nulls: Vec<bool>,
}

/// A UI-owned projection of one bounded `TablePageRecord` plus Rune's table state.
#[derive(Default)]
pub struct GridState {
    table_key: String,
    schema_generation: Option<u64>,
    columns: Vec<GridColumn>,
    /// One shared metadata copy per installed page, for read-only consumers
    /// (the filter editor) that would otherwise deep-clone the schema per row
    /// or per frame.
    shared_metadata: Rc<[TableColumnRecord]>,
    column_indices: std::collections::HashMap<String, usize>,
    rows: Vec<GridRow>,
    /// Cell under the pointer, used to preserve Rune Table's row click target
    /// (and therefore its full selection behavior) while opening exact cells.
    hovered_cell: Option<(usize, usize)>,
    pending_cell_activation: Option<(usize, usize)>,
    find_query: String,
    find_matches: Vec<grid_find::GridFindMatch>,
    find_hit_set: HashSet<(usize, usize)>,
    /// Source page index for each visible row. Rebuilt when find or local sort
    /// state changes, then read in O(1) for every cell on every frame.
    visible_to_source: Vec<usize>,
    find_current: usize,
    table: TableState,
    local_order: Option<Vec<usize>>,
    local_sort_enabled: bool,
    database_sort: Option<(String, SortDir)>,
    /// Full ordered server sort list (primary first). Length > 1 means a
    /// secondary sort was added; the header then shows each key's priority.
    database_sort_keys: Vec<(String, SortDir)>,
    diff: Option<Arc<SnapshotDiff>>,
    header_menu: Option<(usize, (f32, f32))>,
    menu_origin: (f32, f32),
    selected_columns: std::collections::BTreeSet<usize>,
    /// Keyboard column cursor, engaged by Left/Right. An index into `columns`;
    /// `None` until the user moves it, so Enter keeps its pre-cursor behavior.
    column_cursor: Option<usize>,
    /// Per-tab, process-lifetime names hidden from the grid presentation only.
    /// Copy/export/inspector keep reading every column from `columns`/`rows`.
    hidden_columns: HashSet<String>,
    cell_menu: Option<(cell_menu::CellTarget, (f32, f32))>,
    local_sort_error: Option<String>,
    /// Width overrides observed by the last view build. Rune's header resize
    /// handle reports a divider double-click by resetting a column's width, so
    /// a present -> absent transition is the autofit request signal.
    width_snapshot: RefCell<HashMap<String, f32>>,
    /// Autofit widths awaiting persistence into Rune's table state.
    autofit_pending: RefCell<Vec<(String, f32)>>,
}

/// One cell's presentation inputs, derived in a single pass for a visible row.
struct CellView<'a> {
    source_row: usize,
    value: &'a str,
    is_null: bool,
    changed: bool,
    hit: bool,
    truncated: bool,
}

#[cfg(test)]
impl GridState {
    pub(crate) fn visual_review_menu(&mut self, header: bool) {
        if header {
            self.header_menu = Some((1, (120.0, 32.0)));
        } else {
            self.cell_menu = Some((cell_menu::target_at(self, 0, 1).unwrap(), (120.0, 52.0)));
        }
    }
}

/// Decoded, bounded page projection. Construct this away from the UI thread;
/// installing it only swaps vectors and resets small interaction state.
#[derive(Debug)]
pub struct PreparedGridPage {
    table_key: String,
    schema_generation: u64,
    effective_sort: Option<(String, SortDir)>,
    columns: Vec<GridColumn>,
    /// The full metadata records, owned once. Installed as one shared slice so
    /// read-only consumers never deep-clone the schema.
    metadata: Vec<TableColumnRecord>,
    rows: Vec<GridRow>,
}

/// Bounded raw input copied for background page-local sorting.
pub struct LocalSortSource {
    pub table_key: String,
    pub column: usize,
    pub column_name: String,
    pub column_type: String,
    pub direction: Direction,
    pub kinds: Vec<ColumnKind>,
    pub rows: Vec<Vec<(Option<String>, bool)>>,
}

pub fn prepare_local_sort(
    source: LocalSortSource,
) -> Option<(String, String, SortDir, Vec<usize>)> {
    if source.column >= source.kinds.len()
        || source
            .rows
            .iter()
            .any(|row| row.len() != source.kinds.len())
    {
        return None;
    }
    let rows = source
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(index, (raw, truncated))| -> Option<CellValue> {
                    Some(match raw {
                        None => CellValue::Null,
                        Some(value) if *truncated => CellValue::TruncatedText(value.clone()),
                        Some(value) => match source.kinds[index] {
                            ColumnKind::Boolean => CellValue::Boolean(
                                value == "1" || value.eq_ignore_ascii_case("true"),
                            ),
                            ColumnKind::SignedInteger => value
                                .parse()
                                .map(CellValue::Signed)
                                .unwrap_or_else(|_| CellValue::Text(value.clone())),
                            ColumnKind::UnsignedInteger => value
                                .parse()
                                .map(CellValue::Unsigned)
                                .unwrap_or_else(|_| CellValue::Text(value.clone())),
                            ColumnKind::FloatingPoint => value
                                .parse()
                                .map(CellValue::Float)
                                .unwrap_or_else(|_| CellValue::Text(value.clone())),
                            ColumnKind::Decimal => CellValue::Decimal(value.clone()),
                            ColumnKind::Date => CellValue::Date(value.clone()),
                            ColumnKind::DateTime => CellValue::DateTime(value.clone()),
                            ColumnKind::Time => CellValue::Time(value.clone()),
                            ColumnKind::Bytes => CellValue::Bytes(decode_hex_bytes(value)?),
                            ColumnKind::Json | ColumnKind::Text | ColumnKind::Null => {
                                CellValue::Text(value.clone())
                            }
                        },
                    })
                })
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    let indexes = local_page_sort::sorted_row_indexes(
        &rows,
        source.column,
        Some(&source.column_type),
        source.direction,
    )?;
    let direction = match source.direction {
        Direction::Ascending => SortDir::Ascending,
        Direction::Descending => SortDir::Descending,
    };
    Some((source.table_key, source.column_name, direction, indexes))
}

fn decode_hex_bytes(value: &str) -> Option<Vec<u8>> {
    let bytes = value.strip_prefix("0x")?.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    bytes
        .chunks_exact(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok()?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect()
}

fn is_timestamp_type(data_type: &str) -> bool {
    TimestampKind::from_mysql_type(data_type).is_some()
}

/// Owned, bounded raw input for rebuilding presentation text off the UI thread.
/// It must be `Send`, so shared page handles are copied into owned text here
/// (only on an explicit timestamp preference change, never per frame).
#[derive(Clone)]
pub struct TimestampSourceSnapshot {
    pub table_key: String,
    pub data_types: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: Vec<Vec<bool>>,
}

/// Supplies the grid state when the Rune app has other state in its root model.
pub trait GridStateAccess {
    fn grid_state(&self) -> &GridState;
    fn grid_state_mut(&mut self) -> &mut GridState;

    /// Hosts that support row deletion opt in here. Default off keeps every
    /// existing grid embedding unchanged.
    fn can_delete_rows(&self) -> bool {
        false
    }

    /// Hosts that have FK metadata in the in-memory schema tier opt in here.
    /// The default keeps every existing grid embedding (including SQL results
    /// and test scenes) unchanged: no FK action is offered.
    fn related_table_for(
        &self,
        _target: &cell_menu::CellTarget,
    ) -> Option<cell_menu::RelatedTable> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridError {
    MissingColumnMetadata,
    InvalidPageShape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderSortScope {
    Database,
    SecondaryDatabase,
    CurrentPage,
    Clear,
}

/// Timestamp display actions available from a timestamp column's header menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderTimestampAction {
    Raw,
    Local,
    Utc,
    Relative,
    UseGlobalDefault,
}

/// Captured browse context used to reject a menu action after navigation or a
/// page/schema replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderTimestampContext {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub tab_id: String,
    pub page_generation: u64,
    pub schema_generation: u64,
}

/// Current checked state and captured identity for one timestamp column menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeaderTimestampOptions {
    pub mode: crate::settings::TimestampDisplayMode,
    pub use_global_default: bool,
    pub context: HeaderTimestampContext,
}

impl GridState {
    /// Install a decoded page. `prepared` should be produced on a background
    /// worker by [`prepare_page`] so decoding/formatting does not block Rune.
    pub fn install_page(&mut self, prepared: PreparedGridPage) {
        let new_table = self.table_key != prepared.table_key;
        let schema_changed = self.schema_generation != Some(prepared.schema_generation);
        if new_table || schema_changed {
            self.clear_column_selection();
            self.column_cursor = None;
            self.table = TableState::new()
                .key(format!("grid:{}", prepared.table_key))
                .multi_select(true);
            self.width_snapshot.borrow_mut().clear();
            self.autofit_pending.borrow_mut().clear();
        }
        self.table_key = prepared.table_key;
        self.schema_generation = Some(prepared.schema_generation);
        self.columns = prepared.columns;
        self.shared_metadata = prepared.metadata.into();
        self.column_indices = self
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| (column.id.clone(), index))
            .collect();
        self.rows = prepared.rows;
        self.local_order = None;
        self.diff = None;
        self.hovered_cell = None;
        self.pending_cell_activation = None;
        self.header_menu = None;
        self.cell_menu = None;
        // A refresh of the same table keeps the user's find query and rebuilds
        // the lens over the new rows. A table/tab switch or a schema change
        // still clears it — those are different row sets and column meanings.
        if !new_table && !schema_changed {
            self.find_matches = self.visible_find_matches();
        } else {
            self.find_query.clear();
            self.find_matches.clear();
        }
        self.find_current = 0;
        self.refresh_find_indexes();
        if let Some((name, direction)) = prepared.effective_sort {
            self.database_sort = Some((name.clone(), direction));
            self.database_sort_keys = vec![(name.clone(), direction)];
            if let Some(column) = self.columns.iter().find(|column| column.name == name) {
                self.table.set_sort(column.id.clone(), direction);
            } else {
                self.table.clear_sort();
            }
        } else {
            self.database_sort = None;
            self.database_sort_keys.clear();
            self.table.clear_sort();
        }
    }

    /// Replaces the header's full ordered sort list after a page install. The
    /// primary is still reported by `database_sort`; this carries only the
    /// in-memory priority list used for the header indicator and menu state.
    pub fn set_database_sort_keys(&mut self, keys: Vec<(String, SortDir)>) {
        self.database_sort_keys = keys;
    }

    pub fn database_sort_keys(&self) -> &[(String, SortDir)] {
        &self.database_sort_keys
    }

    /// Drop rows from the retained page snapshot by stable identity after a
    /// successful delete. Returns the number of rows removed. Derived source-row
    /// coordinates are remapped into the compacted page so the retained lens,
    /// find highlights and selection keep pointing at the same surviving rows.
    pub fn remove_rows_by_identity(&mut self, identities: &[String]) -> usize {
        if identities.is_empty() || self.rows.is_empty() {
            return 0;
        }
        let removed: HashSet<&str> = identities.iter().map(String::as_str).collect();
        let old_len = self.rows.len();
        let mut remap: Vec<Option<usize>> = Vec::with_capacity(old_len);
        let mut kept: Vec<GridRow> = Vec::with_capacity(old_len);
        for row in self.rows.drain(..) {
            if removed.contains(row.id.as_str()) {
                remap.push(None);
            } else {
                remap.push(Some(kept.len()));
                kept.push(row);
            }
        }
        let removed_count = old_len - kept.len();
        self.rows = kept;
        if removed_count == 0 {
            return 0;
        }

        let map = |old: usize| -> Option<usize> { remap.get(old).copied().flatten() };
        if let Some(order) = self.local_order.take() {
            self.local_order = Some(order.into_iter().filter_map(|old| map(old)).collect());
        }
        self.find_matches = std::mem::take(&mut self.find_matches)
            .into_iter()
            .filter_map(|hit| {
                map(hit.row).map(|row| grid_find::GridFindMatch {
                    row,
                    column: hit.column,
                })
            })
            .collect();

        // Diff coordinates belong to the old row set; keep them off surviving
        // rows rather than showing misleading highlights after compaction.
        self.reset_diff();
        self.hovered_cell = self
            .hovered_cell
            .and_then(|(row, column)| map(row).map(|row| (row, column)));
        self.pending_cell_activation = self
            .pending_cell_activation
            .and_then(|(row, column)| map(row).map(|row| (row, column)));
        if let Some((target, point)) = self.cell_menu.take() {
            if let Some(source_row) = map(target.source_row) {
                self.cell_menu = Some((
                    cell_menu::CellTarget {
                        source_row,
                        ..target
                    },
                    point,
                ));
            }
        }

        // TableState selects by stable row id and has no per-row deselect. The
        // delete flow removes the whole selection together, so clearing it here
        // leaves every surviving row's selection intact.
        if removed.iter().any(|id| self.table.is_selected(id)) {
            self.table.clear_selection();
        }

        self.reorder_find_matches();
        removed_count
    }

    pub fn column_metadata(&self) -> Vec<TableColumnRecord> {
        self.shared_metadata.to_vec()
    }

    /// The installed page's column metadata as one shared slice. Callers that
    /// only read it (filter editor handlers) clone the handle, not the schema.
    pub fn column_metadata_shared(&self) -> Rc<[TableColumnRecord]> {
        Rc::clone(&self.shared_metadata)
    }

    pub fn schema_generation(&self) -> Option<u64> {
        self.schema_generation
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
    pub fn visible_row_count(&self) -> usize {
        if self.find_query.is_empty() {
            self.rows.len()
        } else {
            grid_find::visible_source_indices(&self.find_matches).len()
        }
    }

    pub fn set_local_sort_enabled(&mut self, enabled: bool) {
        self.local_sort_enabled = enabled;
        if !enabled {
            self.local_order = None;
            if let Some((column, direction)) = &self.database_sort {
                if let Some(column) = self.columns.iter().find(|item| &item.name == column) {
                    self.table.set_sort(column.id.clone(), *direction);
                }
            } else {
                self.table.clear_sort();
            }
        }
        self.reorder_find_matches();
    }

    pub fn local_sort_enabled(&self) -> bool {
        self.local_sort_enabled
    }
    pub fn local_sort_error(&self) -> Option<&str> {
        self.local_sort_error.as_deref()
    }

    pub fn install_diff(&mut self, diff: Option<Arc<SnapshotDiff>>) {
        self.diff = diff;
    }

    pub fn diff(&self) -> Option<&SnapshotDiff> {
        self.diff.as_deref()
    }

    pub fn reset_diff(&mut self) {
        self.diff = None;
    }

    pub fn apply_local_sort(&mut self, column_name: &str, direction: SortDir) -> bool {
        let Some(source) = self.local_sort_source(column_name, direction) else {
            return false;
        };
        let result = prepare_local_sort(source);
        self.install_local_sort_result(result)
    }

    pub fn local_sort_source(
        &self,
        column_name: &str,
        direction: SortDir,
    ) -> Option<LocalSortSource> {
        let column = self
            .columns
            .iter()
            .position(|column| column.name == column_name)?;
        Some(LocalSortSource {
            table_key: self.table_key.clone(),
            column,
            column_name: column_name.to_owned(),
            column_type: self.columns[column].data_type.clone(),
            direction: match direction {
                SortDir::Ascending => Direction::Ascending,
                SortDir::Descending => Direction::Descending,
            },
            kinds: self.columns.iter().map(|column| column.kind).collect(),
            rows: self
                .rows
                .iter()
                .map(|row| {
                    row.raw_values
                        .iter()
                        .enumerate()
                        .map(|(index, value)| {
                            (
                                value.as_deref().map(str::to_owned),
                                row.truncated.get(index).copied().unwrap_or(false),
                            )
                        })
                        .collect()
                })
                .collect(),
        })
    }

    pub fn table_key(&self) -> &str {
        &self.table_key
    }

    pub fn install_local_sort_result(
        &mut self,
        result: Option<(String, String, SortDir, Vec<usize>)>,
    ) -> bool {
        self.local_sort_error = None;
        let Some((table_key, column_name, direction, order)) = result else {
            self.local_sort_error = Some(
                "Local sorting is unavailable because this page contains truncated values.".into(),
            );
            return false;
        };
        if self.table_key != table_key {
            return false;
        }
        if order.len() != self.rows.len() || order.iter().any(|&row| row >= self.rows.len()) {
            return false;
        }
        let Some(column) = self
            .columns
            .iter()
            .find(|column| column.name == column_name)
        else {
            return false;
        };
        self.local_order = Some(order);
        self.table.set_sort(column.id.clone(), direction);
        self.reorder_find_matches();
        true
    }

    /// Source column indices still presented in the grid, in ascending order.
    /// Hidden columns stay in copy/export/inspector; only find and rendering use this.
    fn visible_find_columns(&self) -> Vec<usize> {
        self.columns
            .iter()
            .enumerate()
            .filter(|(_, column)| !self.hidden_columns.contains(&column.name))
            .map(|(index, _)| index)
            .collect()
    }

    /// Find hits over the presented columns only. Hit coordinates stay in source
    /// space so grid highlighting, copy/export and inspector indices keep agreeing.
    fn visible_find_matches(&self) -> Vec<grid_find::GridFindMatch> {
        grid_find::matches_rows_visible(
            self.rows.iter().map(|row| row.values.as_slice()),
            &self.find_query,
            &self.visible_find_columns(),
        )
    }

    fn reorder_find_matches(&mut self) {
        self.find_matches = self.visible_find_matches();
        if let Some(order) = &self.local_order {
            let mut rank = vec![usize::MAX; self.rows.len()];
            for (position, source) in order.iter().copied().enumerate() {
                if let Some(slot) = rank.get_mut(source) {
                    *slot = position;
                }
            }
            self.find_matches
                .sort_by_key(|hit| rank.get(hit.row).copied().unwrap_or(usize::MAX));
        } else {
            self.find_matches.sort_by_key(|hit| hit.row);
        }
        self.find_current = 0;
        self.refresh_find_indexes();
    }

    /// Rebuild both bounded find indexes after a find/sort mutation. The
    /// visible mapping mirrors the former on-demand derivation: a local sort
    /// supplies the order and find keeps only rows with at least one hit.
    fn refresh_find_indexes(&mut self) {
        self.find_hit_set = self
            .find_matches
            .iter()
            .map(|hit| (hit.row, hit.column))
            .collect();
        self.visible_to_source = if self.find_query.is_empty() {
            self.local_order
                .clone()
                .unwrap_or_else(|| (0..self.rows.len()).collect())
        } else if let Some(order) = &self.local_order {
            let hit_rows = self
                .find_matches
                .iter()
                .map(|hit| hit.row)
                .collect::<HashSet<_>>();
            order
                .iter()
                .copied()
                .filter(|source| hit_rows.contains(source))
                .collect()
        } else {
            grid_find::visible_source_indices(&self.find_matches)
        };
    }

    pub fn set_find_query(&mut self, query: String) {
        let trimmed = query.trim();
        if self.find_query == trimmed {
            return;
        }
        self.find_query = trimmed.to_owned();
        self.reorder_find_matches();
    }

    pub fn find_query(&self) -> &str {
        &self.find_query
    }
    pub fn find_count(&self) -> usize {
        self.find_matches.len()
    }
    pub fn find_hit(&self, row: usize, column: usize) -> bool {
        self.find_hit_set.contains(&(row, column))
    }
    pub fn remember_hovered_cell_for_row(&mut self, row: usize) {
        let hovered = self
            .hovered_cell
            .filter(|(hovered_row, _)| *hovered_row == row);
        if self.pending_cell_activation.is_none() || hovered.is_some() {
            self.pending_cell_activation = hovered;
        }
    }
    pub fn take_pending_cell_activation(&mut self) -> Option<(usize, usize)> {
        self.pending_cell_activation.take()
    }
    /// The typed menu target for the cell under the pointer, if any. Used by
    /// the ⌥-click shortcut so it shares the context menu's exact identity.
    pub fn hovered_cell_target(&self) -> Option<cell_menu::CellTarget> {
        let (row, column) = self.hovered_cell?;
        cell_menu::target_at(self, row, column)
    }
    pub fn find_count_text(&self) -> String {
        grid_find::count_text(self.find_current, self.find_matches.len(), &self.find_query)
    }
    pub fn find_next(&mut self) {
        self.find_current = grid_find::next_index(self.find_current, self.find_matches.len());
        self.select_current_find_row();
    }
    pub fn find_previous(&mut self) {
        self.find_current = grid_find::previous_index(self.find_current, self.find_matches.len());
        self.select_current_find_row();
    }
    pub fn reveal_current_find(&mut self, tx: &mut Tx) {
        if let Some(hit) = self.find_matches.get(self.find_current) {
            if let Some(id) = self.row_id(hit.row).map(str::to_owned) {
                self.table.reveal(id, tx);
            }
        }
    }
    fn select_current_find_row(&mut self) {
        if let Some(hit) = self.find_matches.get(self.find_current) {
            if let Some(id) = self.row_id(hit.row).map(str::to_owned) {
                self.table.select(id);
            }
        }
    }
    fn visible_source_row(&self, visible: usize) -> Option<usize> {
        self.visible_to_source.get(visible).copied().or_else(|| {
            // A retained page can gain rows without a find/sort change; those
            // rows keep the identity mapping derived at install time.
            (self.find_query.is_empty() && self.local_order.is_none() && visible < self.rows.len())
                .then_some(visible)
        })
    }

    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    pub fn selected_column(&self) -> Option<usize> {
        self.selected_columns.iter().next().copied()
    }
    /// Visible column indices, left to right.
    fn visible_columns(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.columns.len())
            .filter(|&index| !self.hidden_columns.contains(&self.columns[index].name))
    }
    /// The column the keyboard cursor is on, clamped to a visible column.
    /// `None` until Left/Right engages the cursor.
    pub fn cursor_column(&self) -> Option<usize> {
        let requested = self.column_cursor?;
        let visible = self.visible_columns().collect::<Vec<_>>();
        if visible.contains(&requested) {
            return Some(requested);
        }
        if visible.is_empty() {
            return None;
        }
        Some(
            visible
                .iter()
                .copied()
                .find(|&index| index > requested)
                .unwrap_or(visible[visible.len() - 1]),
        )
    }
    /// Moves the keyboard column cursor one visible column left or right,
    /// engaging it at the first (Right) or last (Left) visible column when it
    /// had no position yet. Returns the column it lands on.
    pub fn move_column_cursor(&mut self, delta: isize) -> Option<usize> {
        let visible = self.visible_columns().collect::<Vec<_>>();
        if visible.is_empty() {
            return None;
        }
        let position = match self
            .cursor_column()
            .and_then(|column| visible.iter().position(|&index| index == column))
        {
            Some(position) => position as isize,
            None if delta < 0 => visible.len() as isize,
            None => -1,
        };
        let next = (position + delta).clamp(0, visible.len() as isize - 1) as usize;
        self.column_cursor = visible.get(next).copied();
        // A pointer-selected cell is no longer what Enter should open once the
        // keyboard cursor moves.
        self.pending_cell_activation = None;
        self.column_cursor
    }
    /// The cell the keyboard acts on: the table's cursor row and the column cursor.
    pub fn cursor_cell(&self) -> Option<(usize, usize)> {
        let row = self
            .table
            .cursor()
            .and_then(|id| row_index_for_id(self, id))
            .or_else(|| self.selected_row_indices().first().copied())?;
        let column = self.cursor_column()?;
        (column < self.columns.len()).then_some((row, column))
    }
    /// The typed target under the column cursor, for cell actions.
    pub fn cursor_cell_target(&self) -> Option<cell_menu::CellTarget> {
        let (row, column) = self.cursor_cell()?;
        cell_menu::target_at(self, row, column)
    }
    /// Menu selection replaces the entire column scope.
    pub fn select_column(&mut self, column: usize) {
        self.clear_column_selection();
        if column < self.columns.len() {
            self.selected_columns.insert(column);
        }
    }
    pub fn clear_column_selection(&mut self) {
        self.selected_columns.clear();
    }
    pub fn export_column_scope(&self) -> Option<Vec<usize>> {
        (!self.selected_columns.is_empty()).then(|| self.selected_columns.iter().copied().collect())
    }

    /// Presentation-only hidden columns. These affect only which columns the
    /// grid renders; raw values, copy/export and the inspector stay complete.
    pub fn is_column_hidden(&self, column_name: &str) -> bool {
        self.hidden_columns.contains(column_name)
    }
    pub fn hidden_column_count(&self) -> usize {
        self.hidden_columns.len()
    }
    pub fn visible_column_count(&self) -> usize {
        self.columns
            .iter()
            .filter(|column| !self.hidden_columns.contains(&column.name))
            .count()
    }
    pub fn toggle_column_hidden(&mut self, column_name: &str) {
        if !self.hidden_columns.remove(column_name) {
            self.hidden_columns.insert(column_name.to_owned());
        }
        self.reorder_find_matches();
    }
    pub fn show_all_columns(&mut self) {
        self.hidden_columns.clear();
        self.reorder_find_matches();
    }

    /// Rune's stable identity for the row at a current page index.
    pub fn row_identity_at(&self, index: usize) -> Option<&str> {
        self.row_id(index)
    }
    pub fn visible_row_identity_at(&self, index: usize) -> Option<&str> {
        self.visible_source_row(index)
            .and_then(|source| self.row_id(source))
    }

    /// Rune's namespaced identity for the schema column at an index.
    pub fn column_identity_at(&self, index: usize) -> Option<&str> {
        self.columns.get(index).map(|column| column.id.as_str())
    }

    pub fn table_state(&self) -> &TableState {
        &self.table
    }

    pub fn table_state_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    fn row_id(&self, index: usize) -> Option<&str> {
        self.rows.get(index).map(|row| row.id.as_str())
    }

    fn cell(&self, row: usize, column_id: &str) -> Option<&str> {
        let column = *self.column_indices.get(column_id)?;
        let Some(source_row) = self.visible_source_row(row) else {
            return None;
        };
        self.rows
            .get(source_row)
            .and_then(|item| item.values.get(column))
            .map(|value| &**value)
    }

    fn cell_is_null(&self, row: usize, column_id: &str) -> bool {
        let Some(column) = self.column_indices.get(column_id) else {
            return false;
        };
        let Some(source_row) = self.visible_source_row(row) else {
            return false;
        };
        self.rows
            .get(source_row)
            .and_then(|item| item.nulls.get(*column))
            .copied()
            .unwrap_or(false)
    }

    fn cell_view(&self, visible_row: usize, column: usize) -> Option<CellView<'_>> {
        let source_row = self.visible_source_row(visible_row)?;
        let row = self.rows.get(source_row)?;
        let value = match row.render_values.get(column).and_then(Option::as_deref) {
            Some(flattened) => flattened,
            None => row.values.get(column)?.as_ref(),
        };
        let is_null = row.nulls.get(column).copied().unwrap_or(false);
        let changed = self.diff.as_ref().is_some_and(|diff| {
            diff.changed_cell_set
                .contains(&crate::snapshot_diff::DiffCell {
                    row: source_row,
                    column,
                })
        });
        let hit = self.find_hit(source_row, column);
        let truncated = row.truncated.get(column).copied().unwrap_or(false);
        Some(CellView {
            source_row,
            value,
            is_null,
            changed,
            hit,
            truncated,
        })
    }

    /// Raw cell value for clipboard serialization. SQL NULL is `None`; display
    /// labels and truncation markers are never returned here.
    pub fn raw_cell_value(&self, row: usize, column: usize) -> Option<&str> {
        self.rows.get(row)?.raw_values.get(column)?.as_deref()
    }

    /// Presentation value used by grid/inspector/find. Clipboard and edit
    /// paths must continue to use `raw_cell_value`.
    pub fn display_cell_value(&self, row: usize, column: usize) -> Option<&str> {
        self.rows.get(row)?.values.get(column).map(|value| &**value)
    }

    pub fn timestamp_source_snapshot(&self) -> TimestampSourceSnapshot {
        TimestampSourceSnapshot {
            table_key: self.table_key.clone(),
            data_types: self
                .columns
                .iter()
                .map(|column| column.data_type.clone())
                .collect(),
            rows: self
                .rows
                .iter()
                .map(|row| {
                    row.raw_values
                        .iter()
                        .map(|value| value.as_deref().map(str::to_owned))
                        .collect()
                })
                .collect(),
            truncated: self.rows.iter().map(|row| row.truncated.clone()).collect(),
        }
    }

    /// Replaces only presentation strings and find matches for the same
    /// retained page. Returns false if a newer page has been installed.
    pub fn install_timestamp_projection(
        &mut self,
        table_key: &str,
        values: Vec<Vec<String>>,
    ) -> bool {
        if self.table_key != table_key
            || values.len() != self.rows.len()
            || values.iter().any(|row| row.len() != self.columns.len())
        {
            return false;
        }
        for (row, values) in self.rows.iter_mut().zip(values) {
            row.values = values.into_iter().map(Arc::from).collect();
        }
        self.find_matches = self.visible_find_matches();
        self.find_current = 0;
        self.refresh_find_indexes();
        true
    }

    /// Whether the FFI marked this cell's non-NULL value as a bounded preview.
    pub fn cell_is_truncated(&self, row: usize, column: usize) -> bool {
        self.rows
            .get(row)
            .and_then(|item| item.truncated.get(column))
            .copied()
            .unwrap_or(false)
    }

    /// Truncated cells inside `rows`, limited to the export column scope, so a
    /// caller can fetch exactly the values a copy or export would reject.
    pub fn truncated_cells_in_rows(&self, rows: &[usize]) -> Vec<(usize, usize)> {
        let columns = self
            .export_column_scope()
            .unwrap_or_else(|| (0..self.column_count()).collect());
        let mut cells = Vec::new();
        for &row in rows {
            for &column in &columns {
                if self.cell_is_truncated(row, column) {
                    cells.push((row, column));
                }
            }
        }
        cells
    }

    /// Installs a complete value fetched for a truncated preview. Only this
    /// cell stops being a preview; the page keeps its identity and every other
    /// cell stays byte-identical.
    pub fn install_full_cell_value(&mut self, row: usize, column: usize, value: Option<String>) {
        let Some(item) = self.rows.get_mut(row) else {
            return;
        };
        if column >= item.values.len() {
            return;
        }
        let raw = value.map(Arc::from);
        let text: Arc<str> = raw.clone().unwrap_or_else(|| Arc::from(""));
        item.render_values[column] = match flatten_cell_display(&text) {
            Cow::Borrowed(_) => None,
            Cow::Owned(flattened) => Some(flattened),
        };
        item.raw_values[column] = raw;
        item.values[column] = text;
        item.truncated[column] = false;
    }

    /// Selected bounded page rows, in canonical ascending page-index order.
    pub fn has_primary_key(&self) -> bool {
        self.columns.iter().any(|column| column.primary_key)
    }

    pub fn selected_row_indices(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&index| {
                self.row_id(index)
                    .is_some_and(|id| self.table.is_selected(id))
            })
            .collect()
    }

    /// Owned raw rows for clipboard/export serializers, which consume owned
    /// cells. The installed page itself keeps only one shared allocation per
    /// cell, so this copy is made only when the user asks for an export.
    fn raw_rows_for_export(&self) -> Vec<Vec<clipboard_export::Cell>> {
        self.rows
            .iter()
            .map(|row| {
                row.raw_values
                    .iter()
                    .map(|value| value.as_deref().map(str::to_owned))
                    .collect()
            })
            .collect()
    }

    /// Copy all columns for selected rows in schema order using the Swift CSV
    /// convention: SQL NULL is empty and literal `NULL` remains text. Any
    /// truncated preview in a selected row rejects the entire export.
    pub fn selected_rows_csv(&self) -> Result<String, ExportError> {
        let selected = self.selected_row_indices();
        if selected.is_empty() {
            return Err(ExportError::EmptySelection);
        }
        let scope = self.export_column_scope();
        let checked_columns = scope
            .as_deref()
            .map(<[usize]>::to_vec)
            .unwrap_or_else(|| (0..self.column_count()).collect());
        for &row in &selected {
            if checked_columns
                .iter()
                .any(|&column| self.cell_is_truncated(row, column))
            {
                return Err(ExportError::TruncatedPreview);
            }
        }
        let headers = self
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let rows = self.raw_rows_for_export();
        clipboard_export::export_csv(&headers, &rows, &selected, scope.as_deref())
    }

    /// Build every clipboard representation of the selected rows from one
    /// snapshot. The `string` form is produced by the same CSV serializer as
    /// [`Self::selected_rows_csv`], so the existing plain-text bytes do not
    /// change when the richer forms are added.
    pub fn selected_rows_pasteboard_forms(
        &self,
    ) -> Result<crate::clipboard_pasteboard::PasteboardForms, ExportError> {
        let selected = self.selected_row_indices();
        if selected.is_empty() {
            return Err(ExportError::EmptySelection);
        }
        let scope = self.export_column_scope();
        let checked_columns = scope
            .as_deref()
            .map(<[usize]>::to_vec)
            .unwrap_or_else(|| (0..self.column_count()).collect());
        for &row in &selected {
            if checked_columns
                .iter()
                .any(|&column| self.cell_is_truncated(row, column))
            {
                return Err(ExportError::TruncatedPreview);
            }
        }
        let headers = self
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let rows = self.raw_rows_for_export();
        Ok(crate::clipboard_pasteboard::PasteboardForms {
            string: clipboard_export::export_csv(&headers, &rows, &selected, scope.as_deref())?,
            tabular_text: clipboard_export::export_tsv(
                &headers,
                &rows,
                &selected,
                scope.as_deref(),
            )?,
            html: clipboard_export::export_html(&headers, &rows, &selected, scope.as_deref())?,
        })
    }

    /// Export the selected bounded page rows as typed JSON in schema order.
    /// It reads only the installed snapshot and rejects any selected preview.
    pub fn selected_rows_json(&self) -> Result<String, ExportError> {
        let selected = self.selected_row_indices();
        if selected.is_empty() {
            return Err(ExportError::EmptySelection);
        }
        let scope = self.export_column_scope();
        let checked_columns = scope
            .clone()
            .unwrap_or_else(|| (0..self.column_count()).collect());
        for &row in &selected {
            if checked_columns
                .iter()
                .any(|&column| self.cell_is_truncated(row, column))
            {
                return Err(ExportError::TruncatedPreview);
            }
        }
        let headers = self
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let data_types = self
            .columns
            .iter()
            .map(|column| column.data_type.clone())
            .collect::<Vec<_>>();
        let kinds = self
            .columns
            .iter()
            .map(|column| column.kind)
            .collect::<Vec<_>>();
        let rows = self.raw_rows_for_export();
        clipboard_export::export_typed_json(
            &headers,
            &data_types,
            &kinds,
            &rows,
            &selected,
            scope.as_deref(),
        )
    }

    /// Export selected rows using the typed serializer. `table_name` must come
    /// from validated host context; the synthetic grid identity is never parsed.
    pub fn selected_rows_typed(
        &self,
        table_name: &str,
        format: TypedExportFormat,
        options: &ExportOptions,
    ) -> Result<String, ExportError> {
        let (page, selected) = self.selected_export_snapshot(table_name)?;
        clipboard_export::export_typed_page(&page, &selected, format, options)
    }

    /// Capture every row in the bounded page as owned data, for exporting a
    /// whole query result rather than just the current selection.
    pub fn all_rows_export_snapshot(
        &self,
        table_name: &str,
    ) -> Result<(TypedExportPage, Vec<usize>), ExportError> {
        let columns = self
            .columns
            .iter()
            .map(|column| ExportColumn {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                kind: column.kind,
                is_primary_key: column.primary_key,
            })
            .collect();
        let rows = self.raw_rows_for_export();
        let truncated = self.rows.iter().map(|row| row.truncated.clone()).collect();
        let page = TypedExportPage {
            table: table_name.to_owned(),
            columns,
            rows,
            truncated,
        };
        Ok((page, (0..self.rows.len()).collect()))
    }

    /// Capture the selected rows and all serializer inputs as owned bounded data.
    /// Workers can safely retain this value while the visible page changes.
    pub fn selected_export_snapshot(
        &self,
        table_name: &str,
    ) -> Result<(TypedExportPage, Vec<usize>), ExportError> {
        let selected = self.selected_row_indices();
        if selected.is_empty() {
            return Err(ExportError::EmptySelection);
        }
        let columns = self
            .columns
            .iter()
            .map(|column| ExportColumn {
                name: column.name.clone(),
                data_type: column.data_type.clone(),
                kind: column.kind,
                is_primary_key: column.primary_key,
            })
            .collect();
        let rows = self.raw_rows_for_export();
        let truncated = self.rows.iter().map(|row| row.truncated.clone()).collect();
        let page = TypedExportPage {
            table: table_name.to_owned(),
            columns,
            rows,
            truncated,
        };
        Ok((page, selected))
    }

    pub fn render_export_snapshot(
        page: &TypedExportPage,
        selected: &[usize],
        format: TypedExportFormat,
        options: &ExportOptions,
    ) -> Result<String, ExportError> {
        clipboard_export::export_typed_page(page, selected, format, options)
    }
}

/// Decode one bounded FFI page away from the UI thread. If `page.columns` is
/// absent, pass the caller's cached metadata only when it belongs to the same
/// table and schema generation.
/// `table_key` should be the stable profile/database/table identity.
pub fn prepare_page(
    table_key: impl Into<String>,
    page: &TablePageRecord,
    cached_columns: Option<&[TableColumnRecord]>,
) -> Result<PreparedGridPage, GridError> {
    prepare_page_with_timestamps(
        table_key,
        page,
        cached_columns,
        crate::settings::TimestampDisplayMode::Raw,
        0,
    )
}

fn cached_metadata(
    cached_columns: Option<&[TableColumnRecord]>,
) -> Result<Vec<TableColumnRecord>, GridError> {
    cached_columns
        .filter(|columns| !columns.is_empty())
        .map(|columns| columns.to_vec())
        .ok_or(GridError::MissingColumnMetadata)
}

/// Decode and format one bounded page on its caller's worker. Raw values stay
/// untouched in `raw_values`; only the presentation projection and find index
/// see the rendered timestamp text.
pub fn prepare_page_with_timestamps(
    table_key: impl Into<String>,
    page: &TablePageRecord,
    cached_columns: Option<&[TableColumnRecord]>,
    timestamp_mode: crate::settings::TimestampDisplayMode,
    now: i64,
) -> Result<PreparedGridPage, GridError> {
    let table_key = table_key.into();
    // A zero-row page carries no column chunks at all (chunks are column-wise
    // slices of the rows), so its chunk count cannot match `column_count`.
    // Validate chunk shape only for pages that actually contain rows.
    let empty_page = page.row_count == 0;
    if page.row_count > page.page_size
        || (!empty_page && page.column_chunks.len() != page.column_count as usize)
    {
        return Err(GridError::InvalidPageShape);
    }

    // An empty result may omit columns and chunks entirely, or declare the
    // column count while still omitting metadata/chunks. Reuse the caller's
    // cached schema in either case so a zero-row page decodes into a valid empty
    // grid instead of a decode failure. On a first visit (or any SQL result)
    // there is no cached schema either; synthesize a zero-column empty grid so
    // the page still installs with its own schema generation/effective sort.
    // A non-empty page that omits metadata, or whose metadata disagrees with
    // its declared shape, is still rejected.
    let shape_omitted = empty_page;
    let metadata = if empty_page
        && page.columns.as_ref().is_none_or(Vec::is_empty)
        && cached_columns.is_none_or(|columns| columns.is_empty())
    {
        Vec::new()
    } else {
        match &page.columns {
            Some(columns) if !columns.is_empty() => {
                if !shape_omitted && columns.len() != page.column_count as usize {
                    return Err(GridError::InvalidPageShape);
                }
                columns.clone()
            }
            Some(_) => {
                if !shape_omitted {
                    return Err(GridError::InvalidPageShape);
                }
                cached_metadata(cached_columns)?
            }
            None => {
                let cached = cached_metadata(cached_columns)?;
                if !shape_omitted && cached.len() != page.column_count as usize {
                    return Err(GridError::InvalidPageShape);
                }
                cached
            }
        }
    };

    let columns: Vec<GridColumn> = metadata
        .iter()
        .enumerate()
        .map(|(index, column)| GridColumn {
            id: format!(
                "{}|schema:{}|column:{}:{}",
                table_key.len(),
                table_key,
                page.schema_generation,
                column.name
            ),
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            kind: page
                .column_chunks
                .get(index)
                .map_or(ColumnKind::Text, |chunk| chunk.kind),
            primary_key: column.column_key == "PRI",
            numeric: is_numeric_type(&column.data_type),
            timestamp_like: is_timestamp_type(&column.data_type),
            cell_key_suffix: format!("-{index}"),
        })
        .collect();
    let row_count = page.row_count as usize;
    let timestamp_renderer =
        crate::timestamp_host::TimestampRenderContext::new(timestamp_mode, now);
    let timestamp_kinds = columns
        .iter()
        .map(|column| TimestampKind::from_mysql_type(&column.data_type))
        .collect::<Vec<_>>();
    let primary_keys = columns
        .iter()
        .enumerate()
        .filter_map(|(index, column)| column.primary_key.then_some(index))
        .collect::<Vec<_>>();
    // Columnar values are indexed by non-null slot; computing those slots once
    // per chunk avoids rescanning the null bitmap for every row and column.
    let row_to_slot: Vec<Vec<usize>> = (0..columns.len())
        .map(|column| {
            page.column_chunks
                .get(column)
                .map_or_else(Vec::new, |chunk| row_to_slots(chunk, row_count))
        })
        .collect();
    let mut rows: Vec<GridRow> = (0..row_count)
        .map(|row| {
            let decoded = (0..columns.len())
                .map(|column| decode_page_cell(page, column, row, &row_to_slot[column]))
                .collect::<Vec<_>>();
            let mut values = Vec::with_capacity(decoded.len());
            let mut raw_values = Vec::with_capacity(decoded.len());
            let mut truncated = Vec::with_capacity(decoded.len());
            let mut nulls = Vec::with_capacity(decoded.len());
            for (column, (raw, was_truncated)) in decoded.into_iter().enumerate() {
                truncated.push(was_truncated);
                nulls.push(raw.is_none());
                let Some(value) = raw else {
                    values.push(Arc::from(if timestamp_kinds[column].is_some() {
                        "—"
                    } else {
                        "NULL"
                    }));
                    raw_values.push(None);
                    continue;
                };
                // One allocation owns the text. Display reuses it whenever the
                // only possible rewrite is a no-op, so values/raw_values alias.
                let raw: Arc<str> = Arc::from(value);
                let rendered: Arc<str> = match timestamp_kinds[column] {
                    Some(kind) => timestamp_renderer.render_kind(&raw, kind).into(),
                    None => Arc::clone(&raw),
                };
                values.push(if was_truncated {
                    format!("{rendered} …").into()
                } else {
                    rendered
                });
                raw_values.push(Some(raw));
            }
            let render_values = values
                .iter()
                .map(|value| match flatten_cell_display(value) {
                    Cow::Borrowed(_) => None,
                    Cow::Owned(flattened) => Some(flattened),
                })
                .collect();
            let id = row_identity(&table_key, page, row, &primary_keys, &columns, &row_to_slot);
            GridRow {
                id,
                values,
                render_values,
                raw_values,
                truncated,
                nulls,
            }
        })
        .collect();
    // Even inconsistent primary-key metadata must not give Rune duplicate
    // element identities. Disambiguate every member of a duplicate group.
    let mut identity_counts = HashMap::new();
    for row in &rows {
        *identity_counts.entry(row.id.clone()).or_insert(0usize) += 1;
    }
    for (ordinal, row) in rows.iter_mut().enumerate() {
        if identity_counts[&row.id] > 1 {
            row.id = format!("{}:duplicate:{}:{}", row.id, page.offset, ordinal);
        }
    }
    Ok(PreparedGridPage {
        table_key,
        schema_generation: page.schema_generation,
        effective_sort: page.effective_sort.as_ref().map(|sort| {
            let direction = match sort.direction {
                TableSortDirection::Ascending => SortDir::Ascending,
                TableSortDirection::Descending => SortDir::Descending,
            };
            (sort.column.clone(), direction)
        }),
        columns,
        metadata,
        rows,
    })
}

/// Build the upstream Rune table over the current page. `on_sort` must issue the
/// corresponding bounded FFI request; this adapter does not sort displayed values
/// locally or claim that a header click has changed the database result order.
pub fn build<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
) -> El {
    build_with_actions(state, kit, on_sort, None, None)
}

/// Build the grid with optional row navigation callbacks. These callbacks run
/// on the app state and receive an index into the current bounded page; they
/// should open the existing inspector/session state and must not fetch inside
/// Rune's event callback.
pub fn build_with_actions<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
) -> El {
    build_with_cell_actions(state, kit, on_sort, on_select, on_inspect, None)
}

/// Build the grid with optional row actions and exact cell activation. The cell
/// callback receives a bounded-page row index and schema column index. Cell
/// hover tracking leaves pointer presses on Rune's row element, preserving its
/// existing selection semantics while routing a double press to the cell.
pub fn build_with_cell_actions<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
    on_cell_open: Option<fn(&mut S, usize, usize, &mut Tx)>,
) -> El {
    build_with_cell_menu_actions(
        state,
        kit,
        on_sort,
        on_select,
        on_inspect,
        on_cell_open,
        None,
    )
}

/// Build the grid with typed exact-cell context-menu and open dispatch.
/// Targets identify the immutable source-page row and schema column, even
/// when the visible page is locally sorted or filtered by find. The host owns
/// clipboard, full-value resolution, filter mutation, and scratchpad work.
pub fn build_with_cell_menu_actions<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
    on_cell_open: Option<fn(&mut S, usize, usize, &mut Tx)>,
    on_cell_intent: Option<fn(&mut S, cell_menu::CellTarget, cell_menu::CellMenuIntent, &mut Tx)>,
) -> El {
    build_with_header_menu_actions(
        state,
        kit,
        on_sort,
        on_select,
        on_inspect,
        on_cell_open,
        on_cell_intent,
        None,
    )
}

/// Additive header-menu adapter. Existing grid builders retain their original menu behavior.
pub fn build_with_header_menu_actions<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
    on_cell_open: Option<fn(&mut S, usize, usize, &mut Tx)>,
    on_cell_intent: Option<fn(&mut S, cell_menu::CellTarget, cell_menu::CellMenuIntent, &mut Tx)>,
    on_header_sort: Option<fn(&mut S, &str, HeaderSortScope, SortDir, &mut Tx)>,
) -> El {
    build_with_header_menu_actions_and_timestamps(
        state,
        kit,
        on_sort,
        on_select,
        on_inspect,
        on_cell_open,
        on_cell_intent,
        on_header_sort,
        None,
        None,
    )
}

/// Header menu adapter with optional per-column timestamp display actions.
/// Existing grid callers keep the original header menu unless both timestamp
/// callbacks are provided.
pub fn build_with_header_menu_actions_and_timestamps<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
    on_cell_open: Option<fn(&mut S, usize, usize, &mut Tx)>,
    on_cell_intent: Option<fn(&mut S, cell_menu::CellTarget, cell_menu::CellMenuIntent, &mut Tx)>,
    on_header_sort: Option<fn(&mut S, &str, HeaderSortScope, SortDir, &mut Tx)>,
    on_timestamp_options: Option<fn(&S, &str) -> Option<HeaderTimestampOptions>>,
    on_timestamp_action: Option<
        fn(&mut S, &str, &HeaderTimestampContext, HeaderTimestampAction, &mut Tx),
    >,
) -> El {
    build_with_header_menu_layer(
        state,
        kit,
        on_sort,
        on_select,
        on_inspect,
        on_cell_open,
        on_cell_intent,
        on_header_sort,
        on_timestamp_options,
        on_timestamp_action,
        None,
    )
}

/// Render-only flattening of embedded line breaks in a cell preview. The stored
/// display string is never mutated: copy, export, find, autofit and the inspector
/// keep the exact value. Only the text placed in a grid cell is flattened, so a
/// preview carrying CR/LF stays on one line at the table's standard row height.
fn flatten_cell_display(value: &str) -> Cow<'_, str> {
    if !value
        .as_bytes()
        .iter()
        .any(|byte| matches!(byte, b'\r' | b'\n'))
    {
        return Cow::Borrowed(value);
    }
    Cow::Owned(
        value
            .replace("\r\n", " ")
            .replace('\r', " ")
            .replace('\n', " "),
    )
}

/// Paint-only highlights over the matched substring inside a cell. The current
/// match cell is stronger; every other hit keeps a light accent wash.
fn find_match_highlights(
    value: &str,
    query: &str,
    current_cell: bool,
    accent: rune::Color,
    text_color: rune::Color,
) -> Vec<rune::TextHighlight> {
    if query.is_empty() {
        return Vec::new();
    }
    let background = accent.alpha(if current_cell { 0.45 } else { 0.22 });
    grid_find::match_ranges(value, query)
        .into_iter()
        .enumerate()
        .map(|(index, range)| {
            rune::TextHighlight::new(range, background)
                .color(text_color)
                .key(format!("grid-find-match-{index}"))
        })
        .collect()
}

fn refresh_highlight_colors(dark: bool) -> (rune::Color, rune::Color) {
    let colors = if dark {
        ["#245E41", "#A7F3C2"]
    } else {
        ["#A8E7BC", "#0D482A"]
    };
    let [cell, text] = colors.map(crate::theme::color);
    (cell, text)
}

/// Mount menu surfaces above surrounding toolbars while keeping their point anchors
/// in the grid's local coordinate system. Existing builders keep local surfaces.
pub fn build_with_header_menu_layer<S: GridStateAccess + 'static>(
    state: &S,
    kit: &rune_kit::Kit,
    on_sort: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static,
    on_select: Option<fn(&mut S, usize, &mut Tx)>,
    on_inspect: Option<fn(&mut S, usize, &mut Tx)>,
    on_cell_open: Option<fn(&mut S, usize, usize, &mut Tx)>,
    on_cell_intent: Option<fn(&mut S, cell_menu::CellTarget, cell_menu::CellMenuIntent, &mut Tx)>,
    on_header_sort: Option<fn(&mut S, &str, HeaderSortScope, SortDir, &mut Tx)>,
    on_timestamp_options: Option<fn(&S, &str) -> Option<HeaderTimestampOptions>>,
    on_timestamp_action: Option<
        fn(&mut S, &str, &HeaderTimestampContext, HeaderTimestampAction, &mut Tx),
    >,
    menu_layer: Option<&mut Vec<El>>,
) -> El {
    let cell_font = kit.ty.mono.features("'tnum' 1");
    let cell_text = kit.c.text_base;
    let muted_text = kit.c.text_muted;
    let find_accent = kit.c.text_accent;
    let (diff_wash, diff_text) = refresh_highlight_colors(kit.dark);
    // Keep the cell wash behind the value so only the fill animates.
    let with_wash = move |base: El, changed: bool| {
        if changed {
            el().w_full()
                .h_full()
                .child(
                    el().pin(Some(-4.0), Some(2.0), Some(-4.0), Some(2.0))
                        .fill(diff_wash)
                        .radius(3.0)
                        .sequence(rune::Sequence::new(DIFF_WASH_FADE))
                        .key("diff-wash"),
                )
                .child(base)
        } else {
            base
        }
    };
    let changed_font = rune::TextStyle {
        weight: 700.0,
        ..cell_font
    };
    let autofit_enabled = on_header_sort.is_some();
    let mut autofit_widths = HashMap::new();
    if autofit_enabled {
        let grid = state.grid_state();
        let current = grid
            .columns
            .iter()
            .filter_map(|column| {
                grid.table_state()
                    .column_width(&column.id)
                    .map(|width| (column.id.clone(), width))
            })
            .collect::<HashMap<_, _>>();
        let previous = grid.width_snapshot.replace(current.clone());
        for id in previous.keys().filter(|id| !current.contains_key(*id)) {
            if let Some(index) = grid.column_indices.get(id).copied() {
                autofit_widths.insert(id.clone(), autofit_column_width(grid, index, cell_font));
            }
        }
        if !autofit_widths.is_empty() {
            grid.autofit_pending.borrow_mut().extend(
                autofit_widths
                    .iter()
                    .map(|(id, width)| (id.clone(), *width)),
            );
        }
    }
    let sort_keys = state.grid_state().database_sort_keys.clone();
    let columns = state
        .grid_state()
        .columns
        .iter()
        .filter(|column| !state.grid_state().hidden_columns.contains(&column.name))
        .map(|column| {
            let numeric = column.numeric;
            let label = if sort_keys.len() > 1 {
                sort_keys
                    .iter()
                    .position(|(name, _)| name == &column.name)
                    .map(|index| format!("{}  [{}]", column.name, index + 1))
                    .unwrap_or_else(|| column.name.clone())
            } else {
                column.name.clone()
            };
            let table_column = TableColumn::new(column.id.clone(), label)
                .width(
                    autofit_widths
                        .get(&column.id)
                        .copied()
                        .unwrap_or_else(|| default_column_width(column)),
                )
                .min(72.0)
                .sortable();
            if numeric {
                table_column.align(Align::End)
            } else {
                table_column
            }
        })
        .collect::<Vec<_>>();

    let grid_style = table_style(kit);
    let cell_pad = grid_style.cell_pad;
    let selected_accent = kit.c.text_accent;
    let sort_kit = sort_glyph_kit(kit);
    let mut table = Table::new(table_state, table_state_mut, row_count, row_id::<S>)
        .name("Database table rows")
        .style(grid_style)
        .zebra(true)
        .cell(move |state: &S, row, column_id| {
            let Some(column_index) = state.grid_state().column_indices.get(column_id).copied()
            else {
                return Cell::text("").muted();
            };
            let Some(column) = state.grid_state().columns.get(column_index) else {
                return Cell::text("").muted();
            };
            let Some(view) = state.grid_state().cell_view(row, column_index) else {
                return Cell::text("").muted();
            };
            let CellView {
                source_row,
                value,
                is_null,
                changed,
                hit,
                truncated,
            } = view;
            let numeric = column.numeric;
            let selected = column_index == 0
                && state
                    .grid_state()
                    .table_state()
                    .is_selected(row_id(state, row).as_ref());
            let cell_key = format!("grid-cell-{row}{}", column.cell_key_suffix);
            // Header and cells share one alignment: numeric columns sit at the
            // end, everything else at the start. A selected row also carries a
            // leading accent bar, pinned so it never shifts the text.
            let decorate = |line: El| {
                let mut line = line;
                if numeric {
                    line = line.justify_end();
                }
                if selected {
                    line = line.child(
                        el().pin(Some(-cell_pad), Some(0.0), None, Some(0.0))
                            .w(crate::theme::grid::SELECTED_BAR)
                            .fill(selected_accent),
                    );
                }
                line
            };
            // NULL and the empty string are different facts, so they never
            // share the blank look: NULL is an italic "NULL", "" a "''" marker.
            let missing = is_null || value.is_empty();
            let display_value = if is_null && value != "—" {
                "NULL"
            } else if value.is_empty() {
                "\"\""
            } else {
                value
            };
            let value_font = if missing {
                cell_font.italic()
            } else if changed {
                changed_font
            } else {
                cell_font
            };
            let value_color = if missing {
                muted_text
            } else if changed {
                diff_text
            } else {
                cell_text
            };
            let highlights = if hit {
                let grid = state.grid_state();
                let current_cell = grid
                    .find_matches
                    .get(grid.find_current)
                    .is_some_and(|m| m.row == source_row && m.column == column_index);
                find_match_highlights(
                    display_value,
                    &grid.find_query,
                    current_cell,
                    find_accent,
                    cell_text,
                )
            } else {
                Vec::new()
            };
            if on_cell_open.is_some() || on_cell_intent.is_some() {
                let mut content = text(display_value)
                    .key(cell_key)
                    .font(value_font)
                    .color(value_color)
                    .truncate()
                    .shrink()
                    .min_w(0.0);
                // The tooltip owns a full copy of the value; only a truncated
                // preview needs it.
                if truncated {
                    content = content.help_when_truncated(value);
                }
                let content = content.text_highlights(highlights);
                let row_index = source_row;
                let column = column_index;
                let content = decorate(
                    el().w_full()
                        .h_full()
                        .center_y()
                        .child(content)
                        .on_hover_change(move |state: &mut S, inside, tx: &mut Tx| {
                            let grid = state.grid_state_mut();
                            if inside {
                                grid.hovered_cell = Some((row_index, column));
                            } else if grid.hovered_cell == Some((row_index, column)) {
                                grid.hovered_cell = None;
                            }
                            // Hover is read only by event handlers, never by the
                            // view, so it must not force a rebuild per cell.
                            tx.live_only();
                        }),
                );
                Cell::el(with_wash(content, changed))
            } else {
                let content = text(display_value)
                    .key(cell_key)
                    .font(value_font)
                    .color(value_color)
                    .truncate()
                    .shrink()
                    .min_w(0.0)
                    .text_highlights(highlights);
                let cell = decorate(el().w_full().h_full().center_y().child(content));
                Cell::el(with_wash(cell, changed))
            }
        })
        .on_sort(move |state, id, direction, tx| {
            if let Some(name) = state
                .grid_state()
                .columns
                .iter()
                .find(|column| column.id == id)
                .map(|column| column.name.clone())
            {
                on_sort(state, &name, direction, tx);
            }
        });
    if let Some(callback) = on_select {
        table = table.on_select(move |state, id, tx| {
            if let Some(row) = row_index_for_id(state.grid_state(), id) {
                callback(state, row, tx);
            }
        });
    }
    let open_intent = on_cell_intent;
    if on_cell_open.is_some() || on_inspect.is_some() || open_intent.is_some() {
        table = table.on_open(move |state, id, tx| {
            if let Some(row) = row_index_for_id(state.grid_state(), id) {
                // A pointer double press keeps its hovered cell; a keyboard
                // Enter opens the cell under the column cursor.
                let column = cell_column_for_row(state.grid_state(), row)
                    .or_else(|| state.grid_state().cursor_column());
                if let Some(column) = column {
                    if let Some(callback) = open_intent {
                        if let Some(target) = cell_menu::target_at(state.grid_state(), row, column)
                        {
                            callback(state, target, cell_menu::CellMenuIntent::Open, tx);
                        }
                    } else if let Some(callback) = on_cell_open {
                        callback(state, row, column, tx);
                    }
                } else if let Some(callback) = on_inspect {
                    callback(state, row, tx);
                }
            }
        });
    }
    for column in columns {
        table = table.column(column);
    }
    let flush_pending = autofit_enabled && !state.grid_state().autofit_pending.borrow().is_empty();
    let table = table
        .build(state, &sort_kit)
        .on_layout_tx(|state: &mut S, [x, y, _, _], tx| {
            state.grid_state_mut().menu_origin = (x, y);
            tx.live_only();
        })
        .child(
            el().key("autofit-flush")
                .role("none")
                .w(if flush_pending { 1.0 } else { 0.0 })
                .h(0.0)
                .on_layout_tx(move |state: &mut S, _, tx| {
                    let grid = state.grid_state_mut();
                    let pending = std::mem::take(&mut *grid.autofit_pending.borrow_mut());
                    for (id, width) in pending.iter() {
                        grid.table.set_column_width(id.clone(), *width);
                    }
                    if pending.is_empty() {
                        tx.live_only();
                    }
                }),
        )
        .on_secondary_press_local(move |state: &mut S, event, _tx| {
            if event.x < 0.0 {
                return;
            }
            state.grid_state_mut().header_menu = None;
            state.grid_state_mut().cell_menu = None;
            if (0.0..grid_style.header_height).contains(&event.y) {
                let column = header_column_at(state.grid_state(), event.x);
                if let Some(column) = column {
                    open_header_menu(state, column, (event.x, event.y));
                }
            } else if on_cell_intent.is_some() {
                if let Some((row, column)) = state.grid_state().hovered_cell {
                    open_cell_menu(state, row, column, (event.x, event.y));
                }
            }
        });
    let mut overlays = Vec::new();
    let mut anchors = Vec::new();
    if let Some((index, point)) = state.grid_state().header_menu {
        if let Some((column_name, column_type)) = state
            .grid_state()
            .columns
            .get(index)
            .map(|column| (column.name.clone(), column.data_type.clone()))
        {
            let copied_name = column_name.clone();
            let header_sort_name = copied_name.clone();
            let header_sort_name2 = copied_name.clone();
            let header_sort_name3 = copied_name.clone();
            let header_sort_name4 = copied_name.clone();
            let header_sort_name5 = copied_name.clone();
            let hide_name = column_name.clone();
            let can_sort_locally = state
                .grid_state()
                .rows
                .iter()
                .all(|row| !row.truncated.get(index).copied().unwrap_or(false));
            let database_sort = state.grid_state().database_sort.as_ref();
            let database_ascending = state.grid_state().local_order.is_none()
                && database_sort
                    .is_some_and(|(name, dir)| name == &column_name && *dir == SortDir::Ascending);
            let database_descending = state.grid_state().local_order.is_none()
                && database_sort
                    .is_some_and(|(name, dir)| name == &column_name && *dir == SortDir::Descending);
            let local_ascending = state.grid_state().local_order.is_some()
                && state.grid_state().table_state().sort()
                    == Some((
                        state.grid_state().columns[index].id.as_str(),
                        SortDir::Ascending,
                    ));
            let local_descending = state.grid_state().local_order.is_some()
                && state.grid_state().table_state().sort()
                    == Some((
                        state.grid_state().columns[index].id.as_str(),
                        SortDir::Descending,
                    ));
            let secondary_on_column = state
                .grid_state()
                .database_sort_keys
                .iter()
                .any(|(name, _)| name == &column_name);
            let sort_active = database_ascending
                || database_descending
                || local_ascending
                || local_descending
                || secondary_on_column;
            // The secondary-sort control is opt-in: it is mounted only after a
            // database sort exists. Default and single-sort menu geometry stays
            // exactly as F-025 left it.
            let secondary_sort_menu_item =
                if state.grid_state().database_sort.is_some() && on_header_sort.is_some() {
                    let ascending_name = column_name.clone();
                    let descending_name = column_name.clone();
                    let entries = vec![
                        MenuEntry::item(MenuItem::new("Ascending").on_select_tx(
                            move |state: &mut S, tx| {
                                if let Some(callback) = on_header_sort {
                                    callback(
                                        state,
                                        &ascending_name,
                                        HeaderSortScope::SecondaryDatabase,
                                        SortDir::Ascending,
                                        tx,
                                    );
                                }
                                state.grid_state_mut().header_menu = None;
                            },
                        )),
                        MenuEntry::item(MenuItem::new("Descending").on_select_tx(
                            move |state: &mut S, tx| {
                                if let Some(callback) = on_header_sort {
                                    callback(
                                        state,
                                        &descending_name,
                                        HeaderSortScope::SecondaryDatabase,
                                        SortDir::Descending,
                                        tx,
                                    );
                                }
                                state.grid_state_mut().header_menu = None;
                            },
                        )),
                    ];
                    Some(MenuItem::new("Add Secondary Sort").submenu(entries, true))
                } else {
                    None
                };
            let timestamp_menu_item = match (on_timestamp_options, on_timestamp_action) {
                (Some(options_callback), Some(action_callback)) => {
                    options_callback(state, &column_name).map(|options| {
                        let mut entries = Vec::new();
                        for (mode, label, action) in [
                            (
                                crate::settings::TimestampDisplayMode::Raw,
                                "Raw",
                                HeaderTimestampAction::Raw,
                            ),
                            (
                                crate::settings::TimestampDisplayMode::Local,
                                "Local",
                                HeaderTimestampAction::Local,
                            ),
                            (
                                crate::settings::TimestampDisplayMode::Utc,
                                "UTC",
                                HeaderTimestampAction::Utc,
                            ),
                            (
                                crate::settings::TimestampDisplayMode::Relative,
                                "Relative",
                                HeaderTimestampAction::Relative,
                            ),
                        ] {
                            let column = column_name.clone();
                            let context = options.context.clone();
                            entries.push(MenuEntry::item(
                                MenuItem::new(label)
                                    .checked(options.mode == mode)
                                    .on_select_tx(move |state: &mut S, tx| {
                                        action_callback(state, &column, &context, action, tx);
                                        state.grid_state_mut().header_menu = None;
                                    }),
                            ));
                        }
                        entries.push(MenuEntry::Separator);
                        let column = column_name.clone();
                        let context = options.context.clone();
                        entries.push(MenuEntry::item(
                            MenuItem::new("Use global default")
                                .checked(options.use_global_default)
                                .on_select_tx(move |state: &mut S, tx| {
                                    action_callback(
                                        state,
                                        &column,
                                        &context,
                                        HeaderTimestampAction::UseGlobalDefault,
                                        tx,
                                    );
                                    state.grid_state_mut().header_menu = None;
                                }),
                        ));
                        let mode_label = match options.mode {
                            crate::settings::TimestampDisplayMode::Raw => "Raw",
                            crate::settings::TimestampDisplayMode::Local => "Local",
                            crate::settings::TimestampDisplayMode::Utc => "UTC",
                            crate::settings::TimestampDisplayMode::Relative => "Relative",
                        };
                        MenuItem::new(format!("Timestamp display ({mode_label})"))
                            .submenu(entries, true)
                    })
                }
                _ => None,
            };
            let mut header_menu = Menu::new("grid-column-header")
                .trigger(el())
                .open(true)
                .min_width(248.0)
                .gutter(0.0)
                .group_label(format!("{column_name} · {column_type}"))
                .item(
                    MenuItem::new("Sort Database Ascending")
                        .checked(database_ascending)
                        .disabled(on_header_sort.is_none())
                        .on_select_tx(move |state: &mut S, tx| {
                            if let Some(callback) = on_header_sort {
                                callback(
                                    state,
                                    &header_sort_name,
                                    HeaderSortScope::Database,
                                    SortDir::Ascending,
                                    tx,
                                );
                            }
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .item(
                    MenuItem::new("Sort Database Descending")
                        .checked(database_descending)
                        .disabled(on_header_sort.is_none())
                        .on_select_tx(move |state: &mut S, tx| {
                            if let Some(callback) = on_header_sort {
                                callback(
                                    state,
                                    &header_sort_name2,
                                    HeaderSortScope::Database,
                                    SortDir::Descending,
                                    tx,
                                );
                            }
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .separator()
                .item(
                    MenuItem::new("Sort Current Page Ascending")
                        .checked(local_ascending)
                        .disabled(!can_sort_locally || on_header_sort.is_none())
                        .on_select_tx(move |state: &mut S, tx| {
                            if let Some(callback) = on_header_sort {
                                callback(
                                    state,
                                    &header_sort_name3,
                                    HeaderSortScope::CurrentPage,
                                    SortDir::Ascending,
                                    tx,
                                );
                            }
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .item(
                    MenuItem::new("Sort Current Page Descending")
                        .checked(local_descending)
                        .disabled(!can_sort_locally || on_header_sort.is_none())
                        .on_select_tx(move |state: &mut S, tx| {
                            if let Some(callback) = on_header_sort {
                                callback(
                                    state,
                                    &header_sort_name4,
                                    HeaderSortScope::CurrentPage,
                                    SortDir::Descending,
                                    tx,
                                );
                            }
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .separator()
                .item(
                    MenuItem::new("Clear Sort")
                        .disabled(!sort_active || on_header_sort.is_none())
                        .on_select_tx(move |state: &mut S, tx| {
                            if let Some(callback) = on_header_sort {
                                callback(
                                    state,
                                    &header_sort_name5,
                                    HeaderSortScope::Clear,
                                    SortDir::Ascending,
                                    tx,
                                );
                            }
                            state.grid_state_mut().header_menu = None;
                        }),
                );
            if let Some(secondary_sort_item) = secondary_sort_menu_item {
                header_menu = header_menu.item(secondary_sort_item);
            }
            header_menu = header_menu
                .separator()
                .item(
                    MenuItem::new("Select Column")
                        .checked(state.grid_state().selected_columns.contains(&index))
                        .on_select_tx(move |state: &mut S, _tx| {
                            state.grid_state_mut().select_column(index);
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .item(
                    MenuItem::new("Clear Column Selection")
                        .disabled(state.grid_state().selected_column().is_none())
                        .on_select_tx(|state: &mut S, _tx| {
                            state.grid_state_mut().clear_column_selection();
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .separator()
                .item(
                    MenuItem::new("Hide Column")
                        .disabled(state.grid_state().visible_column_count() <= 1)
                        .on_select_tx(move |state: &mut S, _tx| {
                            state.grid_state_mut().toggle_column_hidden(&hide_name);
                            state.grid_state_mut().header_menu = None;
                        }),
                )
                .item(
                    MenuItem::new("Show All Columns")
                        .disabled(state.grid_state().hidden_column_count() == 0)
                        .on_select_tx(|state: &mut S, _tx| {
                            state.grid_state_mut().show_all_columns();
                            state.grid_state_mut().header_menu = None;
                        }),
                );
            if let Some(timestamp_menu_item) = timestamp_menu_item {
                header_menu = header_menu
                    .separator()
                    .item(timestamp_menu_item)
                    .separator();
            }
            let anchor = header_menu
                .item(
                    MenuItem::new("Copy Column Name").on_select_tx(move |state: &mut S, tx| {
                        tx.copy(copied_name.clone());
                        state.grid_state_mut().header_menu = None;
                    }),
                )
                .on_close(|state: &mut S| state.grid_state_mut().header_menu = None)
                .build(kit, &mut overlays);
            anchors.push(anchor.absolute(point.0, point.1).size(0.0, 0.0));
        }
    }
    if let Some((target, point)) = state.grid_state().cell_menu.clone() {
        if let Some(callback) = on_cell_intent {
            let mut menu = Menu::new("grid-cell-menu")
                .trigger(el())
                .open(true)
                .gutter(0.0);
            let related = state.related_table_for(&target);
            let mut actions = cell_menu::actions_for_target_with_related(&target, related.as_ref());
            if state.can_delete_rows() {
                let count = state.grid_state().selected_row_indices().len().max(1);
                actions.push(cell_menu::CellMenuIntent::DeleteRow(count));
            }
            let layout = cell_menu::layout(&actions);
            let item = |action: cell_menu::CellMenuIntent| {
                let item_target = target.clone();
                let mut item = MenuItem::new(action.label());
                if let Some(shortcut) = action.shortcut() {
                    item = item.shortcut(shortcut);
                }
                item.on_select_tx(move |state: &mut S, tx| {
                    callback(state, item_target.clone(), action, tx);
                    state.grid_state_mut().cell_menu = None;
                })
            };
            if layout.copy_value {
                menu = menu.item(item(cell_menu::CellMenuIntent::CopyValue));
            }
            if let Some(operator) = layout.primary_filter {
                menu = menu.item(item(cell_menu::CellMenuIntent::Filter(operator)));
            }
            if let Some(operator) = layout.secondary_filter {
                menu = menu.item(item(cell_menu::CellMenuIntent::Filter(operator)));
            }
            if !layout.filter_overflow.is_empty() {
                let entries = layout
                    .filter_overflow
                    .iter()
                    .map(|operator| {
                        MenuEntry::item(item(cell_menu::CellMenuIntent::Filter(*operator)))
                    })
                    .collect();
                menu = menu.item(MenuItem::new("Filter by value").submenu(entries, true));
            }
            menu = menu.separator();
            if layout.open {
                menu = menu.item(item(cell_menu::CellMenuIntent::Open));
            }
            if layout.inspect {
                menu = menu.item(item(cell_menu::CellMenuIntent::InspectRow));
            }
            if layout.copy_value || !layout.more.is_empty() {
                let mut entries = Vec::new();
                if layout.copy_value {
                    let copy_entries = [
                        TypedExportFormat::Json,
                        TypedExportFormat::Markdown,
                        TypedExportFormat::Csv,
                        TypedExportFormat::JsonLines,
                        TypedExportFormat::InsertSql,
                    ]
                    .into_iter()
                    .map(|format| {
                        let row_target = target.clone();
                        MenuEntry::item(
                            MenuItem::new(cell_menu::format_label(format)).on_select_tx(
                                move |state: &mut S, tx| {
                                    callback(
                                        state,
                                        row_target.clone(),
                                        cell_menu::CellMenuIntent::CopyRowAs(format),
                                        tx,
                                    );
                                    state.grid_state_mut().cell_menu = None;
                                },
                            ),
                        )
                    })
                    .collect();
                    entries.push(MenuEntry::item(
                        MenuItem::new("Copy row as").submenu(copy_entries, true),
                    ));
                }
                entries.extend(
                    layout
                        .more
                        .iter()
                        .map(|action| MenuEntry::item(item(*action))),
                );
                menu = menu.item(MenuItem::new("More").submenu(entries, true));
            }
            let anchor = menu
                .on_close(|state: &mut S| state.grid_state_mut().cell_menu = None)
                .build(kit, &mut overlays);
            anchors.push(anchor.absolute(point.0, point.1).size(0.0, 0.0));
        }
    }
    // Keep both scroll owners and the focusable grid at stable paths when menus
    // mount. Absolute menu layers are siblings of the clipped scrolling content.
    let table = table.children(anchors);
    if let Some(layer) = menu_layer {
        layer.extend(overlays);
        table
    } else {
        table.children(overlays)
    }
}

/// Opens the column header menu for `column` at a table-local point.
fn open_header_menu<S: GridStateAccess>(state: &mut S, column: usize, point: (f32, f32)) {
    let grid = state.grid_state_mut();
    grid.header_menu = Some((column, point));
    grid.cell_menu = None;
}

/// Opens the exact-cell menu for `row`/`column` at a table-local point,
/// selecting the row first so the menu acts on what the keyboard cursor shows.
fn open_cell_menu<S: GridStateAccess>(
    state: &mut S,
    row: usize,
    column: usize,
    point: (f32, f32),
) -> bool {
    let grid = state.grid_state_mut();
    let Some(target) = cell_menu::target_at(grid, row, column) else {
        return false;
    };
    if let Some(id) = grid.row_id(row).map(str::to_owned) {
        if !grid.table_state().is_selected(&id) {
            grid.table_state_mut().select(id);
        }
    }
    grid.cell_menu = Some((target, point));
    grid.header_menu = None;
    true
}

/// The cell a keyboard menu acts on: the table's cursor row and the selected
/// (else hovered, else first) column.
fn focused_menu_cell(grid: &GridState) -> Option<(usize, usize)> {
    let row = grid
        .table_state()
        .cursor()
        .and_then(|id| row_index_for_id(grid, id))
        .or_else(|| grid.selected_row_indices().first().copied())?;
    let column = grid
        .selected_column()
        .or_else(|| {
            grid.hovered_cell
                .filter(|(hovered_row, _)| *hovered_row == row)
                .map(|(_, column)| column)
        })
        .unwrap_or(0);
    (column < grid.column_count()).then_some((row, column))
}

/// Shift+F10 / the Menu key on the focused grid opens the same menu the
/// secondary click does, targeted at the keyboard cursor instead of the pointer.
fn grid_context_menu_key<S: GridStateAccess>(
    state: &mut S,
    event: &rune::KeyEvent,
    cell_menu_enabled: bool,
    first_row_y: f32,
) -> bool {
    if !crate::keybind_catalog::is_context_menu_key(event) {
        return false;
    }
    let Some((row, column)) = focused_menu_cell(state.grid_state()) else {
        return false;
    };
    if cell_menu_enabled {
        open_cell_menu(state, row, column, (12.0, first_row_y))
    } else {
        open_header_menu(state, column, (12.0, 8.0));
        true
    }
}

/// The visible column under a table-local x, from the same widths the table draws.
fn header_column_at(grid: &GridState, x: f32) -> Option<usize> {
    let mut right = 0.0;
    for (index, column) in grid.columns.iter().enumerate() {
        if grid.hidden_columns.contains(&column.name) {
            continue;
        }
        right += grid
            .table_state()
            .column_width(&column.id)
            .unwrap_or_else(|| default_column_width(column))
            .max(72.0);
        if x < right {
            return Some(index);
        }
    }
    None
}

/// Scrolls a built grid sideways while `key` (focus target, `role("grid")`) stays on the
/// table itself. The header and body live in one table subtree, so they move together, and
/// table-local pointer x already includes the offset.
pub fn horizontal_scroll<S: GridStateAccess + 'static>(
    key: &'static str,
    state: &S,
    table: El,
    cell_menu_enabled: bool,
    kit: &rune_kit::Kit,
) -> El {
    let style = table_style(kit);
    let column_cursor = header_column_cursor(state, &style, kit);
    rune::col()
        .key(format!("{key}-hscroll"))
        .role("none")
        .scroll_x()
        .scroll_edge_fade(12.0)
        // The table root owns focus; this ancestor sees only the keys the
        // table passed on, so Left/Right can move the column cursor and the
        // Menu key can open its menu without replacing the table's own handler.
        .on_key(move |state: &mut S, event, _tx| {
            if column_cursor_arrows(state, event) {
                return true;
            }
            grid_context_menu_key(state, event, cell_menu_enabled, 40.0)
        })
        // The table reveals keyboard-selected rows in the scope its TableState
        // names. `key` renames the table root, so that scope stays an ancestor.
        .child(
            rune::col()
                .key(format!("grid:{}", state.grid_state().table_key()))
                .role("none")
                .h_full()
                .child(table.key(key).h_full())
                .child(column_cursor),
        )
}

/// Left/Right move the column cursor while the grid owns focus. Rune's Table
/// ignores them (`handle_key`), so they bubble to the grid's scroll ancestor;
/// text fields and menus inside the grid consume their own arrows first.
fn column_cursor_arrows<S: GridStateAccess>(state: &mut S, event: &rune::KeyEvent) -> bool {
    let mods = event.mods;
    if mods.cmd || mods.ctrl || mods.alt || mods.shift {
        return false;
    }
    let delta = match event.key {
        rune::Key::Left => -1,
        rune::Key::Right => 1,
        _ => return false,
    };
    state.grid_state_mut().move_column_cursor(delta);
    true
}

/// Paints the column cursor over the header at the cursor column's width. It
/// takes no input: a plain element is no hit target, so header presses pass
/// through to the column header underneath.
fn header_column_cursor<S: GridStateAccess>(
    state: &S,
    style: &TableStyle,
    kit: &rune_kit::Kit,
) -> El {
    let grid = state.grid_state();
    let Some(cursor) = grid.cursor_column() else {
        return el().size(0.0, 0.0);
    };
    let mut x = 0.0;
    for (index, column) in grid.columns.iter().enumerate() {
        if grid.hidden_columns.contains(&column.name) {
            continue;
        }
        let width = grid
            .table_state()
            .column_width(&column.id)
            .unwrap_or_else(|| default_column_width(column))
            .max(72.0);
        if index == cursor {
            return rune::col()
                .key("grid-column-cursor")
                .a11y_hidden()
                .absolute(x, 0.0)
                .w(width)
                .h(style.header_height)
                .justify_end()
                .fill(kit.alpha(kit.c.text_accent, 0.10))
                .child(el().w_full().h(2.0).fill(kit.c.text_accent));
        }
        x += width;
    }
    el().size(0.0, 0.0)
}

fn cell_column_for_row(grid: &GridState, row: usize) -> Option<usize> {
    grid.hovered_cell
        .filter(|(hovered_row, column)| *hovered_row == row && *column < grid.column_count())
        .map(|(_, column)| column)
}

fn row_index_for_id(grid: &GridState, id: &str) -> Option<usize> {
    (0..grid.rows.len()).find(|&row| grid.row_id(row) == Some(id))
}

fn table_state<S: GridStateAccess>(state: &S) -> &TableState {
    state.grid_state().table_state()
}

fn table_state_mut<S: GridStateAccess>(state: &mut S) -> &mut TableState {
    state.grid_state_mut().table_state_mut()
}

fn row_count<S: GridStateAccess>(state: &S) -> usize {
    state.grid_state().visible_row_count()
}

fn row_id<'a, S: GridStateAccess>(state: &'a S, index: usize) -> Cow<'a, str> {
    Cow::Borrowed(
        state
            .grid_state()
            .visible_row_identity_at(index)
            .unwrap_or_default(),
    )
}

fn is_numeric_type(data_type: &str) -> bool {
    let name = data_type.to_ascii_lowercase();
    [
        "int", "decimal", "numeric", "float", "double", "real", "bit",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

fn default_column_width(column: &GridColumn) -> f32 {
    let id_like = column.name.eq_ignore_ascii_case("id") || column.name.ends_with("_id");
    if id_like && column.numeric {
        92.0
    } else if column.timestamp_like {
        190.0
    } else if column.numeric {
        120.0
    } else {
        220.0
    }
}

const AUTOFIT_SAMPLE_ROWS: usize = 50;
const AUTOFIT_TEXT_LIMIT: usize = 160;
const AUTOFIT_MAX_WIDTH: f32 = 1200.0;
const AUTOFIT_MIN_WIDTH: f32 = 60.0;
const AUTOFIT_CELL_PADDING: f32 = 36.0;
const AUTOFIT_HEADER_RESERVE: f32 = 44.0;
const AUTOFIT_HEADER_MAX_WIDTH: f32 = 500.0;

fn autofit_sample_rows(row_count: usize) -> Vec<usize> {
    if row_count <= AUTOFIT_SAMPLE_ROWS {
        return (0..row_count).collect();
    }
    let head = (AUTOFIT_SAMPLE_ROWS + 1) / 2;
    let tail = AUTOFIT_SAMPLE_ROWS - head;
    (0..head).chain((row_count - tail)..row_count).collect()
}

fn autofit_percentile(widths: &mut [f32], percentile: f32) -> f32 {
    if widths.is_empty() {
        return 0.0;
    }
    widths.sort_by(f32::total_cmp);
    let index = (percentile / 100.0 * widths.len() as f32) as usize;
    widths[index.min(widths.len() - 1)]
}

/// Width needed to show the header and the 90th-percentile rendered value of a
/// bounded page, sampled from the head and tail of at most 50 rows.
fn autofit_column_width(grid: &GridState, column: usize, font: rune::TextStyle) -> f32 {
    let Some(metadata) = grid.columns.get(column) else {
        return AUTOFIT_MIN_WIDTH;
    };
    let measure = |text: &str| rune::text::measure(text, &[], font, None).0;
    let header_width = (measure(&metadata.name).max(measure(&metadata.data_type))
        + AUTOFIT_HEADER_RESERVE)
        .min(AUTOFIT_HEADER_MAX_WIDTH);
    let mut value_widths = Vec::new();
    for row in autofit_sample_rows(grid.rows.len()) {
        let text = grid
            .display_cell_value(row, column)
            .unwrap_or("")
            .chars()
            .take(AUTOFIT_TEXT_LIMIT)
            .collect::<String>();
        value_widths.push(measure(&text) + AUTOFIT_CELL_PADDING);
    }
    let value_width = autofit_percentile(&mut value_widths, 90.0).min(AUTOFIT_MAX_WIDTH);
    header_width.max(value_width).max(AUTOFIT_MIN_WIDTH).round()
}

fn row_identity(
    table_key: &str,
    page: &TablePageRecord,
    row: usize,
    primary_keys: &[usize],
    columns: &[GridColumn],
    row_to_slot: &[Vec<usize>],
) -> String {
    let mut hasher = DefaultHasher::new();
    table_key.hash(&mut hasher);
    page.schema_generation.hash(&mut hasher);
    if primary_keys.is_empty() {
        page.offset.hash(&mut hasher);
        row.hash(&mut hasher);
        format!("{table_key}:row:{:016x}", hasher.finish())
    } else {
        if primary_keys.iter().any(|&index| {
            let Some(chunk) = page.column_chunks.get(index) else {
                return true;
            };
            let slot = row_to_slot[index][row];
            bitmap_bit(&chunk.null_bitmap, row) || bitmap_bit(&chunk.truncated_bitmap, slot)
        }) {
            // A NULL or previewed primary-key component cannot identify a full
            // row. Stay unique within this bounded page without hashing other
            // cell values.
            page.offset.hash(&mut hasher);
            row.hash(&mut hasher);
            return format!("{table_key}:row:{:016x}", hasher.finish());
        }
        for index in primary_keys {
            columns[*index].id.hash(&mut hasher);
            if let Some(chunk) = page.column_chunks.get(*index) {
                hash_chunk_value(chunk, row, &mut hasher, &row_to_slot[*index]);
            }
        }
        format!("{table_key}:pk:{:016x}", hasher.finish())
    }
}

fn bitmap_bit(bitmap: &[u8], bit: usize) -> bool {
    bitmap
        .get(bit / 8)
        .is_some_and(|byte| byte & (1 << (bit % 8)) != 0)
}

/// Non-null value offset for each row of one chunk, computed in one pass.
fn row_to_slots(chunk: &ColumnChunk, row_count: usize) -> Vec<usize> {
    let mut slots = Vec::with_capacity(row_count);
    let mut slot = 0;
    for row in 0..row_count {
        slots.push(slot);
        if !bitmap_bit(&chunk.null_bitmap, row) {
            slot += 1;
        }
    }
    slots
}

/// Decode one columnar page cell to a raw optional value and truncation flag.
/// The display projection adds `"NULL"` and `" …"` separately.
fn decode_page_cell(
    page: &TablePageRecord,
    column: usize,
    row: usize,
    row_to_slot: &[usize],
) -> (Option<String>, bool) {
    let Some(chunk) = page.column_chunks.get(column) else {
        return (Some(String::new()), false);
    };
    if bitmap_bit(&chunk.null_bitmap, row) || chunk.kind == ColumnKind::Null {
        return (None, false);
    }
    let slot = row_to_slot[row];
    let value = match chunk.kind {
        ColumnKind::Null => return (None, false),
        ColumnKind::Boolean => chunk.int64_values.get(slot).map(|value| {
            if *value == 0 {
                "0".to_owned()
            } else {
                "1".to_owned()
            }
        }),
        ColumnKind::SignedInteger => chunk.int64_values.get(slot).map(ToString::to_string),
        ColumnKind::UnsignedInteger => chunk
            .int64_values
            .get(slot)
            .map(|value| (*value as u64).to_string()),
        ColumnKind::FloatingPoint => chunk.float64_values.get(slot).map(ToString::to_string),
        ColumnKind::Decimal
        | ColumnKind::Text
        | ColumnKind::Date
        | ColumnKind::DateTime
        | ColumnKind::Time
        | ColumnKind::Json => chunk.string_values.get(slot).cloned(),
        ColumnKind::Bytes => chunk.binary_values.get(slot).map(|bytes| {
            let mut value = String::with_capacity(2 + bytes.len() * 2);
            value.push_str("0x");
            for byte in bytes {
                value.push_str(&format!("{byte:02x}"));
            }
            value
        }),
    };
    let truncated = bitmap_bit(&chunk.truncated_bitmap, slot);
    (Some(value.unwrap_or_default()), truncated)
}

fn hash_chunk_value(
    chunk: &ColumnChunk,
    row: usize,
    hasher: &mut DefaultHasher,
    row_to_slot: &[usize],
) {
    let is_null = chunk
        .null_bitmap
        .get(row / 8)
        .is_some_and(|byte| byte & (1 << (row % 8)) != 0);
    is_null.hash(hasher);
    if is_null || chunk.kind == ColumnKind::Null {
        return;
    }
    let index = row_to_slot[row];
    if let Some(value) = chunk.string_values.get(index) {
        0_u8.hash(hasher);
        value.hash(hasher);
    } else if let Some(value) = chunk.int64_values.get(index) {
        1_u8.hash(hasher);
        value.hash(hasher);
    } else if let Some(value) = chunk.float64_values.get(index) {
        2_u8.hash(hasher);
        value.to_bits().hash(hasher);
    } else if let Some(value) = chunk.binary_values.get(index) {
        3_u8.hash(hasher);
        value.hash(hasher);
    } else {
        255_u8.hash(hasher);
        row.hash(hasher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableSortInput};

    thread_local! {
        static GRID_VIEW_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn table_style_selected_fill_uses_the_alpha_token() {
        let kit = rune_theme_opencode::kit(true);
        let style = table_style(&kit);
        assert_eq!(
            style.selected,
            kit.alpha(kit.c.text_accent, crate::theme::grid::SELECTED_ALPHA),
            "the selected row reads its wash from theme::grid::SELECTED_ALPHA"
        );
        assert_eq!(style.selected.a, crate::theme::grid::SELECTED_ALPHA);
        assert_ne!(
            style.selected, style.stripe,
            "selection is not the zebra tint"
        );
    }

    fn page(values: &[i64]) -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "id".into(),
                data_type: "bigint".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::SignedInteger,
                null_bitmap: vec![],
                int64_values: values.to_vec(),
                float64_values: vec![],
                string_values: vec![],
                binary_values: vec![],
                truncated_bitmap: vec![],
            }],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: values.len() as u32,
            column_count: 1,
            schema_generation: 7,
            effective_sort: None,
        }
    }

    fn text_page(values: &[Option<&str>], truncated: &[u8], offset: u64) -> TablePageRecord {
        let mut null_bitmap = vec![0_u8; values.len().div_ceil(8)];
        let mut string_values = Vec::new();
        for (row, value) in values.iter().enumerate() {
            match value {
                Some(value) => string_values.push((*value).to_owned()),
                None => null_bitmap[row / 8] |= 1 << (row % 8),
            }
        }
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "note".into(),
                data_type: "text".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap,
                int64_values: vec![],
                float64_values: vec![],
                string_values,
                binary_values: vec![],
                truncated_bitmap: truncated.to_vec(),
            }],
            offset,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: values.len() as u32,
            column_count: 1,
            schema_generation: 7,
            effective_sort: None,
        }
    }

    fn grid_with_text_values(values: &[Option<&str>]) -> GridState {
        let mut page = text_page(values, &vec![0; values.len()], 0);
        page.page_size = values.len().max(1) as u32;
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/notes", &page, None).unwrap());
        grid
    }

    #[test]
    fn autofit_sample_rows_covers_small_pages_and_head_tail_samples_large_pages() {
        assert!(autofit_sample_rows(0).is_empty());
        assert_eq!(autofit_sample_rows(1), vec![0]);
        assert_eq!(autofit_sample_rows(25), (0..25).collect::<Vec<_>>());
        assert_eq!(autofit_sample_rows(50), (0..50).collect::<Vec<_>>());
        assert_eq!(
            autofit_sample_rows(51),
            (0..25).chain(26..51).collect::<Vec<_>>()
        );
        let sampled = autofit_sample_rows(10_000);
        assert_eq!(sampled.len(), AUTOFIT_SAMPLE_ROWS);
        assert_eq!(&sampled[..25], (0..25).collect::<Vec<_>>().as_slice());
        assert_eq!(
            &sampled[25..],
            (9_975..10_000).collect::<Vec<_>>().as_slice()
        );
    }

    #[test]
    fn autofit_percentile_sorts_in_place_and_handles_empty_and_bounds() {
        let mut widths = [30.0, 10.0, 50.0, 20.0, 40.0];
        assert_eq!(autofit_percentile(&mut widths, 90.0), 50.0);
        assert_eq!(widths, [10.0, 20.0, 30.0, 40.0, 50.0]);
        assert_eq!(autofit_percentile(&mut widths, 0.0), 10.0);
        assert_eq!(autofit_percentile(&mut widths, 40.0), 30.0);
        assert_eq!(autofit_percentile(&mut widths, 100.0), 50.0);
        assert_eq!(autofit_percentile(&mut [], 90.0), 0.0);
        assert_eq!(autofit_percentile(&mut [7.5], 90.0), 7.5);
    }

    #[test]
    fn autofit_column_width_samples_bounded_rows_and_caps_at_1200() {
        let font = rune::TextStyle::new(13.0, 400.0);
        let empty = GridState::default();
        assert_eq!(autofit_column_width(&empty, 0, font), AUTOFIT_MIN_WIDTH);

        let one = grid_with_text_values(&[Some("a")]);
        let twenty_five = grid_with_text_values(&vec![Some("a"); 25]);
        let ten_thousand = grid_with_text_values(&vec![Some("a"); 10_000]);
        let short_width = autofit_column_width(&one, 0, font);
        assert_eq!(autofit_column_width(&twenty_five, 0, font), short_width);
        assert_eq!(autofit_column_width(&ten_thousand, 0, font), short_width);
        assert!(short_width >= AUTOFIT_MIN_WIDTH);
        assert!(short_width <= AUTOFIT_HEADER_MAX_WIDTH);

        let long = "W".repeat(400);
        let long_grid = grid_with_text_values(&vec![Some(long.as_str()); 2]);
        let long_width = autofit_column_width(&long_grid, 0, font);
        assert!(long_width > short_width);
        let capped_font = rune::TextStyle::new(80.0, 400.0);
        assert_eq!(
            autofit_column_width(&long_grid, 0, capped_font),
            AUTOFIT_MAX_WIDTH
        );
    }

    #[test]
    fn autofit_column_width_90th_percentile_excludes_the_top_ten_percent() {
        let font = rune::TextStyle::new(13.0, 400.0);
        let short_width =
            autofit_column_width(&grid_with_text_values(&vec![Some("a"); 20]), 0, font);
        let long = "W".repeat(400);
        let long_width = autofit_column_width(
            &grid_with_text_values(&vec![Some(long.as_str()); 20]),
            0,
            font,
        );
        assert!(long_width > short_width);

        let mut one_long = vec![Some("a"); 20];
        one_long[19] = Some(long.as_str());
        assert_eq!(
            autofit_column_width(&grid_with_text_values(&one_long), 0, font),
            short_width
        );

        let mut two_long = vec![Some("a"); 20];
        two_long[18] = Some(long.as_str());
        two_long[19] = Some(long.as_str());
        assert_eq!(
            autofit_column_width(&grid_with_text_values(&two_long), 0, font),
            long_width
        );

        let mut three_long = vec![Some("a"); 20];
        for slot in three_long.iter_mut().skip(17) {
            *slot = Some(long.as_str());
        }
        assert_eq!(
            autofit_column_width(&grid_with_text_values(&three_long), 0, font),
            long_width
        );

        let mut tail_long = vec![Some("a"); 10_000];
        for slot in tail_long.iter_mut().skip(9_995) {
            *slot = Some(long.as_str());
        }
        assert_eq!(
            autofit_column_width(&grid_with_text_values(&tail_long), 0, font),
            long_width
        );
    }

    #[test]
    fn local_sort_source_decodes_bytes_and_rejects_malformed_color() {
        let source = LocalSortSource {
            table_key: "profile/db/blob_table".into(),
            column: 0,
            column_name: "payload".into(),
            column_type: "blob".into(),
            direction: Direction::Ascending,
            kinds: vec![ColumnKind::Bytes],
            rows: vec![
                vec![(Some("0x0200".into()), false)],
                vec![(Some("0x01ff".into()), false)],
            ],
        };
        assert_eq!(
            prepare_local_sort(source),
            Some((
                "profile/db/blob_table".into(),
                "payload".into(),
                SortDir::Ascending,
                vec![1, 0],
            ))
        );

        let malformed = LocalSortSource {
            table_key: "profile/db/blob_table".into(),
            column: 0,
            column_name: "payload".into(),
            column_type: "blob".into(),
            direction: Direction::Ascending,
            kinds: vec![ColumnKind::Bytes],
            rows: vec![vec![(Some("0x0g".into()), false)]],
        };
        assert!(prepare_local_sort(malformed).is_none());
    }

    #[test]
    fn timestamp_mode_changes_display_and_find_but_keeps_raw_copy_value() {
        let mut page = text_page(&[Some("2024-01-02 03:04:05")], &[], 0);
        page.columns.as_mut().unwrap()[0].name = "created_at".into();
        page.columns.as_mut().unwrap()[0].data_type = "datetime".into();
        let prepared = prepare_page_with_timestamps(
            "profile/db/events",
            &page,
            None,
            crate::settings::TimestampDisplayMode::Relative,
            1_704_164_645,
        )
        .unwrap();
        let mut grid = GridState::default();
        grid.install_page(prepared);
        assert_eq!(grid.display_cell_value(0, 0), Some("in 0 sec."));
        assert_eq!(grid.raw_cell_value(0, 0), Some("2024-01-02 03:04:05"));
        grid.set_find_query("in 0 sec.".into());
        assert_eq!(grid.find_count(), 1);

        let raw = prepare_page_with_timestamps(
            "profile/db/events",
            &page,
            None,
            crate::settings::TimestampDisplayMode::Raw,
            1_704_164_645,
        )
        .unwrap();
        grid.install_page(raw);
        assert_eq!(grid.display_cell_value(0, 0), Some("2024-01-02 03:04:05"));
        assert_eq!(grid.raw_cell_value(0, 0), Some("2024-01-02 03:04:05"));
    }

    #[test]
    fn null_timestamp_cell_renders_em_dash_while_other_nulls_stay_null() {
        let mut datetime_page = text_page(&[None], &[], 0);
        datetime_page.columns.as_mut().unwrap()[0].data_type = "datetime".into();
        let prepared = prepare_page_with_timestamps(
            "profile/db/events",
            &datetime_page,
            None,
            crate::settings::TimestampDisplayMode::Raw,
            0,
        )
        .unwrap();
        assert_eq!(&*prepared.rows[0].values[0], "—");
        assert_eq!(prepared.rows[0].raw_values[0], None);

        let mut int_page = text_page(&[None], &[], 0);
        int_page.columns.as_mut().unwrap()[0].data_type = "int".into();
        let prepared = prepare_page_with_timestamps(
            "profile/db/events",
            &int_page,
            None,
            crate::settings::TimestampDisplayMode::Raw,
            0,
        )
        .unwrap();
        assert_eq!(&*prepared.rows[0].values[0], "NULL");
        assert_eq!(prepared.rows[0].raw_values[0], None);
    }

    #[test]
    fn prepared_text_page_shares_one_allocation_between_display_and_raw_cells() {
        let values = [Some("alpha"), Some("beta beta"), Some("gamma")];
        let prepared = prepare_page("profile/db/notes", &text_page(&values, &[], 0), None).unwrap();
        for row in &prepared.rows {
            for (column, value) in row.values.iter().enumerate() {
                let raw = row.raw_values[column]
                    .as_ref()
                    .expect("text fixture has no NULLs");
                assert!(
                    Arc::ptr_eq(value, raw),
                    "column {column} must not store the same text twice"
                );
            }
        }
    }

    #[test]
    fn prepared_text_page_retains_each_cell_text_once() {
        let values = [Some("alpha"), Some("beta beta"), Some("gamma")];
        let prepared = prepare_page("profile/db/notes", &text_page(&values, &[], 0), None).unwrap();
        let mut seen = HashSet::new();
        let mut unique_bytes = 0usize;
        let mut retained_bytes = 0usize;
        for row in &prepared.rows {
            for value in &row.values {
                retained_bytes += value.len();
                if seen.insert(Arc::as_ptr(value) as *const u8 as usize) {
                    unique_bytes += value.len();
                }
            }
            for raw in row.raw_values.iter().flatten() {
                retained_bytes += raw.len();
                if seen.insert(Arc::as_ptr(raw) as *const u8 as usize) {
                    unique_bytes += raw.len();
                }
            }
        }
        let text_bytes: usize = values.iter().flatten().map(|value| value.len()).sum();
        assert_eq!(unique_bytes, text_bytes, "one heap copy per cell text");
        assert_eq!(
            retained_bytes,
            text_bytes * 2,
            "values and raw_values both reference that single copy"
        );
    }

    #[test]
    fn zero_row_page_with_shape_omitted_reuses_cached_columns() {
        let cached = page(&[]).columns.clone().unwrap();
        let mut empty = page(&[]);
        empty.columns = None;
        empty.column_chunks.clear();
        empty.column_count = 0;

        let prepared = prepare_page_with_timestamps(
            "profile/db/table",
            &empty,
            Some(&cached),
            crate::settings::TimestampDisplayMode::Raw,
            0,
        )
        .unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(prepared.columns.len(), 1);
        assert_eq!(prepared.columns[0].name, "id");

        let mut state = GridState::default();
        state.install_page(prepared);
        assert_eq!(state.row_count(), 0);
        assert_eq!(state.column_metadata().len(), 1);
    }

    #[test]
    fn zero_row_page_keeps_its_own_metadata_without_cached_columns() {
        let mut empty = page(&[]);
        empty.column_chunks.clear();
        empty.column_count = 0;
        let prepared = prepare_page("profile/db/table", &empty, None).unwrap();
        assert!(prepared.rows.is_empty());
        assert_eq!(prepared.columns[0].name, "id");
    }

    #[test]
    fn zero_row_page_without_any_column_metadata_decodes_to_an_empty_grid() {
        let mut empty = page(&[]);
        empty.columns = None;
        empty.column_chunks.clear();
        empty.column_count = 0;

        for columns in [None, Some(Vec::new())] {
            empty.columns = columns;
            let prepared = prepare_page("profile/db/table", &empty, None)
                .expect("an empty result with no cached schema must still install");
            assert!(prepared.rows.is_empty());
            assert!(prepared.columns.is_empty());
            assert_eq!(prepared.schema_generation, empty.schema_generation);

            let mut grid = GridState::default();
            grid.install_page(prepared);
            assert_eq!(grid.row_count(), 0);
            assert!(grid.column_metadata().is_empty());
        }
    }

    #[test]
    fn non_empty_page_without_any_column_metadata_is_still_rejected() {
        let mut rows = page(&[11]);
        rows.columns = None;
        assert!(matches!(
            prepare_page("profile/db/table", &rows, None),
            Err(GridError::MissingColumnMetadata)
        ));
    }

    #[test]
    fn non_empty_malformed_pages_are_still_rejected() {
        let mut too_many_columns = page(&[11]);
        too_many_columns.column_count = 2;
        assert!(matches!(
            prepare_page("profile/db/table", &too_many_columns, None),
            Err(GridError::InvalidPageShape)
        ));

        let mut missing_metadata = page(&[11]);
        missing_metadata.columns = None;
        let mut cached = page(&[]).columns.clone().unwrap();
        cached.push(cached[0].clone());
        assert!(matches!(
            prepare_page("profile/db/table", &missing_metadata, Some(&cached)),
            Err(GridError::InvalidPageShape)
        ));

        let mut shape_omitted = page(&[11]);
        shape_omitted.columns = None;
        shape_omitted.column_count = 0;
        assert!(matches!(
            prepare_page("profile/db/table", &shape_omitted, None),
            Err(GridError::InvalidPageShape)
        ));
    }

    #[test]
    fn empty_page_mounted_grid_keeps_headers_with_no_rows() {
        #[derive(Default)]
        struct EmptyPageState {
            grid: GridState,
        }
        impl GridStateAccess for EmptyPageState {
            fn grid_state(&self) -> &GridState {
                &self.grid
            }
            fn grid_state_mut(&mut self) -> &mut GridState {
                &mut self.grid
            }
        }
        fn view(state: &EmptyPageState, cx: &mut rune::Cx<EmptyPageState>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            build(state, &kit, |_, _, _, _| {})
        }

        let cached = page(&[]).columns.clone().unwrap();
        let mut empty = page(&[]);
        empty.columns = None;
        empty.column_chunks.clear();
        empty.column_count = 0;
        let mut state = EmptyPageState::default();
        state
            .grid
            .install_page(prepare_page("profile/db/table", &empty, Some(&cached)).unwrap());
        let mut runtime =
            rune::Runtime::new(state, view, (900.0, 620.0), rune::Env::new(false, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|element| element.text.as_deref() == Some("id")),
            "the cached column header stays visible on an empty page"
        );
        assert!(
            !elements
                .iter()
                .any(|element| element.text.as_deref() == Some("NULL")),
            "an empty page must not render placeholder cells"
        );
    }

    #[test]
    fn hovering_between_cells_keeps_the_view_build() {
        fn ignore_sort(_: &mut CellActivationState, _: &str, _: SortDir, _: &mut Tx) {}
        fn activation_view(
            state: &CellActivationState,
            cx: &mut rune::Cx<CellActivationState>,
        ) -> El {
            GRID_VIEW_BUILDS.with(|builds| builds.set(builds.get() + 1));
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            build_with_cell_menu_actions(
                state,
                &kit,
                ignore_sort,
                None,
                None,
                Some(record_open),
                None,
            )
        }
        let mut page = text_page(&[Some("alpha"), Some("beta")], &[0, 0], 0);
        page.columns.as_mut().unwrap().push(TableColumnRecord {
            name: "second".into(),
            data_type: "text".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        });
        page.column_chunks.push(ColumnChunk {
            kind: ColumnKind::Text,
            null_bitmap: vec![],
            int64_values: vec![],
            float64_values: vec![],
            string_values: vec!["one".into(), "two".into()],
            binary_values: vec![],
            truncated_bitmap: vec![],
        });
        page.column_count = 2;
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let state = CellActivationState {
            grid,
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let center = |runtime: &rune::Runtime<CellActivationState>, row: usize, column: usize| {
            let key = format!("grid-cell-{row}-{column}");
            let rect = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some(key.as_str()))
                .expect("cell element")
                .rect;
            (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0)
        };
        // The first hover mounts the hover state once; crossing cells afterwards
        // is hover-only state and must not rebuild the view.
        let (x, y) = center(&runtime, 0, 0);
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 60.0);
        let builds = GRID_VIEW_BUILDS.with(std::cell::Cell::get);
        for (row, column) in [(0usize, 1usize), (1, 1), (0, 0)] {
            let (x, y) = center(&runtime, row, column);
            runtime.pointer_move(x, y);
            runtime.frame(1.0 / 60.0);
            assert_eq!(runtime.state.grid.hovered_cell, Some((row, column)));
        }
        assert_eq!(
            GRID_VIEW_BUILDS.with(std::cell::Cell::get),
            builds,
            "hover tracking must not rebuild the view"
        );
    }

    fn wide_text_page(columns: usize, rows: usize) -> TablePageRecord {
        let values: Vec<Option<&str>> = (0..rows).map(|_| Some("value")).collect();
        let mut page = text_page(&values, &vec![0; rows], 0);
        let column = page.columns.as_ref().unwrap()[0].clone();
        let chunk = page.column_chunks[0].clone();
        page.columns = Some(
            (0..columns)
                .map(|index| TableColumnRecord {
                    name: format!("column_{index}"),
                    ..column.clone()
                })
                .collect(),
        );
        page.column_chunks = (0..columns).map(|_| chunk.clone()).collect();
        page.column_count = columns as u32;
        page.page_size = rows as u32;
        page
    }

    #[test]
    fn one_settled_grid_frame_stays_within_its_allocation_budget() {
        fn ignore_sort(_: &mut CellActivationState, _: &str, _: SortDir, _: &mut Tx) {}
        fn alloc_view(state: &CellActivationState, cx: &mut rune::Cx<CellActivationState>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            build_with_cell_menu_actions(
                state,
                &kit,
                ignore_sort,
                None,
                None,
                Some(record_open),
                None,
            )
        }
        const ROWS: usize = 25;
        const COLUMNS: usize = 8;
        let mut grid = GridState::default();
        grid.install_page(
            prepare_page("profile/db/table", &wide_text_page(COLUMNS, ROWS), None).unwrap(),
        );
        let state = CellActivationState {
            grid,
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        let mut runtime = rune::Runtime::new(
            state,
            alloc_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        runtime.frame(1.0 / 60.0);
        let mounted_cells = runtime
            .elements()
            .iter()
            .filter(|element| {
                element
                    .key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("grid-cell-"))
            })
            .count();
        assert!(mounted_cells > 0, "the frame mounts cells");
        runtime.invalidate();
        let (_, allocations) = crate::test_alloc::count(|| runtime.frame(1.0 / 60.0));
        // A cell still owns its key string and display text (plus the kit's own
        // per-cell elements); the budget leaves room for those but not for a
        // lowercased type or a tooltip copy per cell.
        assert!(
            allocations < mounted_cells * 13 + 100,
            "{allocations} allocations for {mounted_cells} mounted cells"
        );
    }

    #[test]
    fn primary_key_row_identity_survives_page_reordering() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &page(&[11, 29]), None).unwrap());
        let first = state.row_id(0).unwrap().to_owned();
        let second = state.row_id(1).unwrap().to_owned();
        let column_id = state.columns[0].id.clone();
        state
            .table_state_mut()
            .set_column_width(column_id.clone(), 240.0);
        state.table_state_mut().select(first.clone());

        state.install_page(prepare_page("profile/db/table", &page(&[29, 11]), None).unwrap());
        assert_eq!(state.row_id(0), Some(second.as_str()));
        assert_eq!(state.row_id(1), Some(first.as_str()));
        assert!(state.table_state().is_selected(&first));
        assert_eq!(state.table_state().column_width(&column_id), Some(240.0));
    }

    #[test]
    fn duplicate_primary_keys_have_distinct_page_scoped_identities() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &page(&[11, 11, 29]), None).unwrap());
        assert_ne!(state.row_id(0), state.row_id(1));
        let first = state.row_id(0).unwrap().to_owned();
        state.table_state_mut().select(first);
        assert!(!state.table_state().is_selected(state.row_id(1).unwrap()));
        let mut next = page(&[11, 11, 29]);
        next.offset = 25;
        let next = prepare_page("profile/db/table", &next, None).unwrap();
        assert_ne!(state.row_id(0), Some(next.rows[0].id.as_str()));
    }

    #[test]
    fn switching_tables_resets_selection_and_column_widths() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/first", &page(&[11]), None).unwrap());
        let old_row = state.row_identity_at(0).unwrap().to_owned();
        let old_column = state.column_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(old_row.clone());
        state
            .table_state_mut()
            .set_column_width(old_column.clone(), 240.0);

        state.install_page(prepare_page("profile/db/second", &page(&[11]), None).unwrap());

        assert_eq!(state.table_state().selected_len(), 0);
        assert_eq!(state.table_state().column_width(&old_column), None);
        assert_ne!(state.row_identity_at(0), Some(old_row.as_str()));
    }

    #[test]
    fn column_cursor_clamps_to_visible_columns_and_resets_with_the_table() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &wide_text_page(3, 1), None).unwrap());
        assert_eq!(
            state.cursor_column(),
            None,
            "arrows have not engaged it yet"
        );
        assert_eq!(state.move_column_cursor(1), Some(0));
        assert_eq!(state.move_column_cursor(1), Some(1));
        assert_eq!(state.move_column_cursor(-1), Some(0));
        assert_eq!(
            state.move_column_cursor(-1),
            Some(0),
            "clamped at the first visible column"
        );
        state.toggle_column_hidden("column_0");
        assert_eq!(state.cursor_column(), Some(1), "a hidden column is skipped");
        state.install_page(prepare_page("profile/db/other", &page(&[1]), None).unwrap());
        assert_eq!(state.cursor_column(), None, "a new table drops the cursor");
    }

    #[test]
    fn display_null_and_truncation_markers_never_enter_raw_export_values() {
        let mut state = GridState::default();
        let page = text_page(&[None, Some("NULL"), Some("preview")], &[0b0000_0010], 0);
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let column_id = state.columns[0].id.clone();

        assert_eq!(state.cell(0, &column_id), Some("NULL"));
        assert!(state.cell_is_null(0, &column_id));
        assert_eq!(state.raw_cell_value(0, 0), None);
        assert!(!state.cell_is_truncated(0, 0));
        assert_eq!(state.cell(1, &column_id), Some("NULL"));
        assert!(!state.cell_is_null(1, &column_id));
        assert_eq!(state.raw_cell_value(1, 0), Some("NULL"));
        assert_eq!(state.cell(2, &column_id), Some("preview …"));
        assert_eq!(state.raw_cell_value(2, 0), Some("preview"));
        assert!(state.cell_is_truncated(2, 0));
    }

    #[test]
    fn multiline_cell_text_is_flattened_for_render_only() {
        let mut state = GridState::default();
        let page = text_page(&[Some("line one\nline two\r\nline three")], &[], 0);
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());

        assert_eq!(
            state.display_cell_value(0, 0),
            Some("line one\nline two\r\nline three")
        );
        assert_eq!(
            state.cell_view(0, 0).map(|view| view.value),
            Some("line one line two line three")
        );
    }

    #[test]
    fn selected_csv_uses_schema_order_and_rejects_truncated_preview() {
        let mut state = GridState::default();
        let page = text_page(&[None, Some("NULL"), Some("preview")], &[0b0000_0010], 0);
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let null_row = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(null_row);
        assert_eq!(state.selected_rows_csv().unwrap(), "note\r\n\r\n");
        let second = state.row_identity_at(1).unwrap().to_owned();
        state.table_state_mut().select(second);
        assert_eq!(state.selected_row_indices(), vec![1]);
        assert_eq!(state.selected_rows_csv().unwrap(), "note\r\nNULL\r\n");
        assert_eq!(state.selected_rows_json().unwrap(), r#"[{"note":"NULL"}]"#);

        let truncated = state.row_identity_at(2).unwrap().to_owned();
        state.table_state_mut().select(truncated);
        assert_eq!(
            state.selected_rows_csv().unwrap_err(),
            ExportError::TruncatedPreview
        );
        assert_eq!(
            state.selected_rows_json().unwrap_err(),
            ExportError::TruncatedPreview
        );
    }

    #[test]
    fn find_lens_maps_noncontiguous_visible_rows_to_source_for_copy_and_activation() {
        let mut state = GridState::default();
        let page = text_page(
            &[Some("skip"), Some("HIT one"), Some("skip"), Some("hit two")],
            &[0],
            0,
        );
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let source_one = state.row_identity_at(1).unwrap().to_owned();
        state.set_find_query(" hit ".into());
        assert_eq!(state.visible_row_count(), 2);
        assert_eq!(state.visible_row_identity_at(0), Some(source_one.as_str()));
        assert_eq!(row_index_for_id(&state, &source_one), Some(1));
        assert_eq!(state.cell(0, &state.columns[0].id), Some("HIT one"));
        assert_eq!(state.selected_row_indices(), Vec::<usize>::new());

        state.find_next();
        assert_eq!(state.selected_row_indices(), vec![3]);
        assert_eq!(state.selected_rows_csv().unwrap(), "note\r\nhit two\r\n");
        state.find_next();
        assert_eq!(state.selected_row_indices(), vec![1]);
        state.find_next(); // wrap to second match
        assert_eq!(state.selected_row_indices(), vec![3]);
        assert_eq!(state.find_count_text(), "2 / 2");
        state.find_previous();
        assert_eq!(state.selected_row_indices(), vec![1]);
        assert_eq!(state.find_count_text(), "1 / 2");

        state.set_find_query(String::new());
        assert_eq!(state.visible_row_count(), 4);
        assert_eq!(state.selected_row_indices(), vec![1]);
        assert_eq!(state.raw_cell_value(1, 0), Some("HIT one"));
    }

    fn alternating_page(rows: usize) -> TablePageRecord {
        let values = (0..rows)
            .map(|row| format!("{} {row:03}", if row % 2 == 0 { "hit" } else { "skip" }))
            .collect::<Vec<_>>();
        let borrowed = values
            .iter()
            .map(|value| Some(value.as_str()))
            .collect::<Vec<_>>();
        let mut page = text_page(&borrowed, &[], 0);
        page.page_size = rows as u32;
        page
    }

    /// Pre-cache derivation, retained as an oracle for the bounded mapping.
    fn legacy_visible_source_row(grid: &GridState, visible: usize) -> Option<usize> {
        if grid.find_query.is_empty() {
            return grid
                .local_order
                .as_ref()
                .and_then(|order| order.get(visible).copied())
                .or_else(|| (visible < grid.rows.len()).then_some(visible));
        }
        if let Some(order) = &grid.local_order {
            return order
                .iter()
                .copied()
                .filter(|source| grid.find_matches.iter().any(|hit| hit.row == *source))
                .nth(visible);
        }
        grid_find::visible_source_indices(&grid.find_matches)
            .get(visible)
            .copied()
    }

    fn assert_cached_mapping_matches_legacy(grid: &GridState) {
        for visible in 0..=grid.rows.len() {
            assert_eq!(
                grid.visible_source_row(visible),
                legacy_visible_source_row(grid, visible),
                "visible row {visible} differs from the derived mapping"
            );
        }
    }

    #[test]
    fn same_table_refresh_keeps_find_and_rebuilds_the_lens() {
        let mut grid = GridState::default();
        let key = "profile/db/table";
        grid.install_page(
            prepare_page(
                key,
                &text_page(&[Some("first row"), Some("other")], &[], 0),
                None,
            )
            .unwrap(),
        );
        grid.set_find_query("first".into());
        assert_eq!(grid.find_count(), 1);
        assert_eq!(grid.visible_row_count(), 1);

        // A fresh page of the same table moves the match to a different row.
        let refreshed = text_page(&[Some("other"), Some("first row again")], &[], 0);
        grid.install_page(prepare_page(key, &refreshed, None).unwrap());
        assert_eq!(grid.find_query(), "first", "refresh must not silence find");
        assert_eq!(grid.find_count(), 1);
        assert_eq!(grid.visible_row_count(), 1);
        assert!(grid.find_hit(1, 0), "hit follows the new page rows");
        assert!(!grid.find_hit(0, 0));

        // A different table is a genuinely different row set: find is cleared.
        grid.install_page(prepare_page("profile/db/other", &refreshed, None).unwrap());
        assert!(grid.find_query().is_empty());
        assert_eq!(grid.find_count(), 0);
    }

    #[test]
    fn find_on_locally_sorted_200_row_page_maps_visible_to_source_correctly() {
        const ROWS: usize = 200;
        let values = (0..ROWS)
            .map(|row| format!("{} {row:03}", if row % 2 == 0 { "hit" } else { "skip" }))
            .collect::<Vec<_>>();
        let borrowed = values
            .iter()
            .map(|value| Some(value.as_str()))
            .collect::<Vec<_>>();
        let mut page = text_page(&borrowed, &[], 0);
        page.page_size = ROWS as u32;
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/sorted", &page, None).unwrap());
        grid.set_local_sort_enabled(true);
        assert!(grid.apply_local_sort("note", SortDir::Descending));
        grid.set_find_query("hit".into());

        let mut expected = (0..ROWS).filter(|row| row % 2 == 0).collect::<Vec<_>>();
        expected.sort_by(|&left, &right| values[right].cmp(&values[left]));
        assert_eq!(grid.visible_row_count(), expected.len());
        let mapped = (0..grid.visible_row_count())
            .map(|visible| grid.visible_source_row(visible).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(mapped, expected);
        for (visible, source) in mapped.into_iter().enumerate() {
            assert_eq!(
                grid.visible_row_identity_at(visible),
                grid.row_identity_at(source)
            );
            assert_eq!(
                grid.cell(visible, &grid.columns[0].id),
                grid.display_cell_value(source, 0)
            );
        }
        assert_cached_mapping_matches_legacy(&grid);
    }

    #[test]
    fn cached_visible_mapping_survives_repeated_frames_and_all_find_sort_mutations() {
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/frames", &alternating_page(48), None).unwrap());
        // install_page rebuilds the mapping to page order.
        assert_cached_mapping_matches_legacy(&grid);
        let identity = grid.visible_to_source.clone();
        for _ in 0..64 {
            grid.set_find_query(String::new());
            assert_eq!(grid.visible_to_source, identity);
            assert_cached_mapping_matches_legacy(&grid);
        }
        // set_find_query narrows to matching source rows.
        grid.set_find_query("hit".into());
        let found = grid.visible_to_source.clone();
        assert_cached_mapping_matches_legacy(&grid);
        assert_ne!(found, identity);
        for _ in 0..64 {
            grid.set_find_query("hit".into());
            assert_eq!(grid.visible_to_source, found);
            assert_cached_mapping_matches_legacy(&grid);
        }
        // install_local_sort_result / reorder_find_matches reorders the lens.
        grid.set_local_sort_enabled(true);
        assert!(grid.apply_local_sort("note", SortDir::Descending));
        let sorted = grid.visible_to_source.clone();
        assert_ne!(sorted, found);
        for _ in 0..64 {
            grid.set_find_query("hit".into());
            assert_eq!(grid.visible_to_source, sorted);
            assert_cached_mapping_matches_legacy(&grid);
        }
        // set_local_sort_enabled(false) clears the local order.
        grid.set_local_sort_enabled(false);
        assert_eq!(grid.visible_to_source, found);
        for _ in 0..64 {
            grid.set_find_query("hit".into());
            assert_eq!(grid.visible_to_source, found);
            assert_cached_mapping_matches_legacy(&grid);
        }
        // Clearing the find query restores every source row.
        grid.set_find_query(String::new());
        assert_eq!(grid.visible_to_source, identity);
        for _ in 0..64 {
            grid.set_find_query(String::new());
            assert_eq!(grid.visible_to_source, identity);
            assert_cached_mapping_matches_legacy(&grid);
        }
        // A timestamp projection replaces the matches even with an unchanged query.
        grid.set_find_query("hit".into());
        let refreshed = vec![vec!["refreshed".to_owned()]; grid.row_count()];
        assert!(grid.install_timestamp_projection("profile/db/frames", refreshed));
        assert_eq!(grid.visible_row_count(), 0);
        assert_cached_mapping_matches_legacy(&grid);
    }

    #[test]
    fn remove_rows_by_identity_rebuilds_find_and_sort_lenses() {
        let values: Vec<Option<&str>> = (0..12)
            .map(|row| Some(if row % 2 == 0 { "hit" } else { "skip" }))
            .collect();
        let mut page = text_page(&values, &[], 0);
        page.page_size = 12;
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/pkless", &page, None).unwrap());
        // No PK column: identity is positional for this page. Sort and find
        // make the visible order differ from the source order.
        grid.set_local_sort_enabled(true);
        assert!(grid.apply_local_sort("note", SortDir::Descending));
        grid.set_find_query("hit".into());

        let before: Vec<String> = (0..grid.visible_row_count())
            .map(|visible| grid.visible_row_identity_at(visible).unwrap().to_owned())
            .collect();
        assert_eq!(before.len(), 6);
        let removed = vec![grid.visible_row_identity_at(2).unwrap().to_owned()];
        let expected: Vec<String> = before
            .iter()
            .filter(|id| !removed.contains(id))
            .cloned()
            .collect();

        assert_eq!(grid.remove_rows_by_identity(&removed), 1);
        assert_eq!(grid.row_count(), 11);
        assert_eq!(grid.visible_row_count(), 5);
        let after: Vec<String> = (0..grid.visible_row_count())
            .map(|visible| grid.visible_row_identity_at(visible).unwrap().to_owned())
            .collect();
        assert_eq!(after, expected);
        assert_cached_mapping_matches_legacy(&grid);
        assert!(grid
            .find_matches
            .iter()
            .all(|hit| hit.row < grid.row_count()));
        assert!(grid.local_order.as_ref().is_some_and(|order| {
            order.len() == grid.row_count() && order.iter().all(|&row| row < grid.row_count())
        }));
    }

    #[test]
    fn remove_rows_by_identity_preserves_surviving_selection_and_remaps_interaction_state() {
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/rows", &page(&[1, 2, 3, 4]), None).unwrap());
        let survivor = grid.row_identity_at(3).unwrap().to_owned();
        grid.table_state_mut().select(survivor.clone());
        grid.hovered_cell = Some((3, 0));
        grid.pending_cell_activation = Some((3, 0));

        let removed = vec![grid.row_identity_at(0).unwrap().to_owned()];
        assert_eq!(grid.remove_rows_by_identity(&removed), 1);
        assert_eq!(grid.row_count(), 3);
        assert!(
            grid.table_state().is_selected(&survivor),
            "a surviving row keeps its selection"
        );
        assert_eq!(grid.hovered_cell, Some((2, 0)));
        assert_eq!(grid.pending_cell_activation, Some((2, 0)));
    }

    #[test]
    fn remove_rows_by_identity_clears_state_for_a_deleted_selected_row() {
        let mut grid = GridState::default();
        grid.install_page(prepare_page("profile/db/rows", &page(&[1, 2, 3]), None).unwrap());
        let selected = grid.row_identity_at(1).unwrap().to_owned();
        grid.table_state_mut().select(selected.clone());
        grid.hovered_cell = Some((1, 0));

        assert_eq!(grid.remove_rows_by_identity(&[selected]), 1);
        assert_eq!(grid.table_state().selected_len(), 0);
        assert_eq!(grid.hovered_cell, None);
    }

    #[test]
    fn null_bitmap_slots_match_quadratic_computation_over_mixed_null_rows() {
        let values: Vec<Option<&str>> = vec![
            Some("a"),
            None,
            Some("b"),
            None,
            None,
            Some("c"),
            Some("d"),
            None,
            Some("e"),
            Some("f"),
            None,
            Some("g"),
        ];
        let mut page = text_page(&values, &[], 11);
        let chunk = &page.column_chunks[0];
        let slots = row_to_slots(chunk, page.row_count as usize);
        assert_eq!(slots.len(), values.len());
        for row in 0..values.len() {
            let legacy = (0..row)
                .filter(|&previous| !bitmap_bit(&chunk.null_bitmap, previous))
                .count();
            assert_eq!(slots[row], legacy, "slot for row {row}");
        }

        let prepared = prepare_page("profile/db/nullslots", &page, None).unwrap();
        let expected_raw = values
            .iter()
            .enumerate()
            .map(|(row, value)| {
                if value.is_some() {
                    chunk.string_values.get(slots[row]).cloned()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let actual_raw = prepared
            .rows
            .iter()
            .map(|row| row.raw_values[0].as_deref().map(str::to_owned))
            .collect::<Vec<_>>();
        assert_eq!(actual_raw, expected_raw);

        // Row identity hashes the same slot for a primary-key chunk with NULLs.
        page.columns.as_mut().unwrap()[0].column_key = "PRI".into();
        let prepared = prepare_page("profile/db/nullslots", &page, None).unwrap();
        let key_id = prepared.columns[0].id.clone();
        let expected_ids = (0..values.len())
            .map(|row| {
                let mut hasher = DefaultHasher::new();
                "profile/db/nullslots".hash(&mut hasher);
                page.schema_generation.hash(&mut hasher);
                let slot = slots[row];
                let is_null = bitmap_bit(&chunk.null_bitmap, row);
                if is_null || bitmap_bit(&chunk.truncated_bitmap, slot) {
                    page.offset.hash(&mut hasher);
                    row.hash(&mut hasher);
                    format!("profile/db/nullslots:row:{:016x}", hasher.finish())
                } else {
                    key_id.hash(&mut hasher);
                    is_null.hash(&mut hasher);
                    0_u8.hash(&mut hasher);
                    chunk.string_values[slot].hash(&mut hasher);
                    format!("profile/db/nullslots:pk:{:016x}", hasher.finish())
                }
            })
            .collect::<Vec<_>>();
        let actual_ids = prepared
            .rows
            .iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>();
        assert_eq!(actual_ids, expected_ids);
    }

    #[test]
    fn typed_export_uses_filtered_source_row_and_explicit_quoted_table() {
        let mut state = GridState::default();
        let page = text_page(
            &[
                Some("skip"),
                Some("hit O'Reilly"),
                Some("skip"),
                Some("hit second"),
            ],
            &[0],
            0,
        );
        state.install_page(prepare_page("opaque/context/key", &page, None).unwrap());
        state.set_find_query("hit".into());
        state.find_next();
        assert_eq!(state.selected_row_indices(), vec![3]);
        assert_eq!(
            state
                .selected_rows_typed(
                    "user`events",
                    TypedExportFormat::JsonLines,
                    &ExportOptions::default()
                )
                .unwrap(),
            "{\"note\":\"hit second\"}\n"
        );
        state.find_previous();
        assert_eq!(state.selected_row_indices(), vec![1]);
        assert_eq!(
            state
                .selected_rows_typed(
                    "user`events",
                    TypedExportFormat::InsertSql,
                    &ExportOptions::default()
                )
                .unwrap(),
            "INSERT INTO `user``events` (`note`) VALUES\n('hit O''Reilly');\n"
        );
    }

    #[test]
    fn typed_export_preserves_null_types_and_options() {
        let mut state = GridState::default();
        state.install_page(prepare_page("context", &page(&[11]), None).unwrap());
        let id = state.row_id(0).unwrap().to_owned();
        state.table_state_mut().select(id);
        assert_eq!(
            state
                .selected_rows_typed(
                    "records",
                    TypedExportFormat::Json,
                    &ExportOptions::default()
                )
                .unwrap(),
            r#"[{"id":11}]"#
        );
        let mut options = ExportOptions::default();
        options.include_column_headers = false;
        assert_eq!(
            state
                .selected_rows_typed("records", TypedExportFormat::Csv, &options)
                .unwrap(),
            "11\r\n"
        );
        options.include_primary_key = false;
        assert_eq!(
            state
                .selected_rows_typed("records", TypedExportFormat::InsertSql, &options)
                .unwrap_err(),
            ExportError::NoColumns
        );
        options.include_primary_key = true;
        options.column_scope = Some(vec![99]);
        assert!(state
            .selected_rows_typed("records", TypedExportFormat::Json, &options)
            .is_err());

        state.install_page(
            prepare_page("text", &text_page(&[None, Some("NULL")], &[0], 0), None).unwrap(),
        );
        for (index, expected) in [(0, r#"[{"note":null}]"#), (1, r#"[{"note":"NULL"}]"#)] {
            let id = state.row_id(index).unwrap().to_owned();
            state.table_state_mut().select(id);
            assert_eq!(
                state
                    .selected_rows_typed(
                        "records",
                        TypedExportFormat::Json,
                        &ExportOptions::default()
                    )
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn typed_export_refuses_empty_truncated_and_malformed_snapshots() {
        let mut state = GridState::default();
        assert_eq!(
            state
                .selected_rows_typed(
                    "records",
                    TypedExportFormat::Json,
                    &ExportOptions::default()
                )
                .unwrap_err(),
            ExportError::EmptySelection
        );
        state.install_page(
            prepare_page("text", &text_page(&[Some("preview")], &[1], 0), None).unwrap(),
        );
        let id = state.row_id(0).unwrap().to_owned();
        state.table_state_mut().select(id);
        assert_eq!(
            state
                .selected_rows_typed(
                    "records",
                    TypedExportFormat::InsertSql,
                    &ExportOptions::default()
                )
                .unwrap_err(),
            ExportError::TruncatedPreview
        );
        state.rows[0].truncated.clear();
        assert_eq!(
            state
                .selected_rows_typed(
                    "records",
                    TypedExportFormat::Json,
                    &ExportOptions::default()
                )
                .unwrap_err(),
            ExportError::InvalidSnapshot
        );
    }

    #[test]
    fn all_rows_export_snapshot_selects_every_row() {
        let mut state = GridState::default();
        state.install_page(
            prepare_page(
                "query:rows",
                &text_page(&[Some("a"), Some("b"), Some("c")], &[0, 0, 0], 0),
                None,
            )
            .unwrap(),
        );
        let (page, selected) = state.all_rows_export_snapshot("query-results").unwrap();
        assert_eq!(page.table, "query-results");
        assert_eq!(selected, vec![0, 1, 2]);
        assert_eq!(page.rows.len(), 3);
    }

    #[test]
    fn immutable_selected_export_capture_survives_visible_page_change() {
        let mut state = GridState::default();
        state.install_page(
            prepare_page(
                "profile/db/table",
                &text_page(&[Some("captured")], &[0], 0),
                None,
            )
            .unwrap(),
        );
        let row = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(row);
        let (page, selected) = state.selected_export_snapshot("records").unwrap();
        state.install_page(
            prepare_page(
                "profile/db/table",
                &text_page(&[Some("replacement")], &[0], 25),
                None,
            )
            .unwrap(),
        );
        let content = GridState::render_export_snapshot(
            &page,
            &selected,
            TypedExportFormat::Json,
            &ExportOptions::default(),
        )
        .unwrap();
        assert_eq!(content, r#"[{"note":"captured"}]"#);
    }

    #[test]
    fn selected_json_exports_typed_numeric_snapshot_values() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &page(&[11, 29]), None).unwrap());
        let row_id = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(row_id);
        assert_eq!(state.selected_rows_json().unwrap(), r#"[{"id":11}]"#);
    }

    #[test]
    fn selected_json_uses_actual_chunk_kind_when_metadata_disagrees() {
        let mut typed_page = page(&[1]);
        typed_page.columns.as_mut().unwrap()[0].data_type = "text".into();
        typed_page.column_chunks[0].kind = ColumnKind::Boolean;
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &typed_page, None).unwrap());
        let row_id = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(row_id);
        assert_eq!(state.selected_rows_json().unwrap(), r#"[{"id":true}]"#);
    }

    #[test]
    fn inspector_preserves_null_type_and_truncation_state() {
        let mut state = GridState::default();
        let page = text_page(&[None, Some("partial")], &[0b0000_0001], 0);
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let null_cell = inspector::inspect_row(&state, 0).unwrap().cells.remove(0);
        let preview = inspector::inspect_row(&state, 1).unwrap().cells.remove(0);
        assert_eq!(null_cell.value, None);
        assert_eq!(null_cell.data_type, "text");
        assert!(!null_cell.truncated);
        assert_eq!(preview.value.as_deref(), Some("partial"));
        assert!(preview.truncated);
    }

    #[test]
    fn no_primary_key_row_identity_uses_page_and_ordinal_not_cell_contents() {
        let first = prepare_page(
            "profile/db/table",
            &text_page(&[Some("before")], &[], 25),
            None,
        )
        .unwrap();
        let second = prepare_page(
            "profile/db/table",
            &text_page(&[Some("after")], &[], 25),
            None,
        )
        .unwrap();
        assert_eq!(first.rows[0].id, second.rows[0].id);
        let other_page = prepare_page(
            "profile/db/table",
            &text_page(&[Some("before")], &[], 50),
            None,
        )
        .unwrap();
        assert_ne!(first.rows[0].id, other_page.rows[0].id);
    }

    #[test]
    fn column_ids_include_table_and_schema_generation() {
        let page = page(&[7]);
        let first = prepare_page("profile/db/first", &page, None).unwrap();
        let other_table = prepare_page("profile/db/second", &page, None).unwrap();
        let mut other_generation_page = page.clone();
        other_generation_page.schema_generation += 1;
        let other_generation =
            prepare_page("profile/db/first", &other_generation_page, None).unwrap();
        assert_ne!(first.columns[0].id, other_table.columns[0].id);
        assert_ne!(first.columns[0].id, other_generation.columns[0].id);
    }

    #[test]
    fn page_adapter_rejects_rows_above_reported_page_bound() {
        let mut malformed = page(&[11]);
        malformed.page_size = 0;
        assert_eq!(
            prepare_page("profile/db/table", &malformed, None).err(),
            Some(GridError::InvalidPageShape)
        );
    }

    #[test]
    fn schema_generation_change_resets_stale_selection_sort_and_width_state() {
        let mut first_page = page(&[11, 29]);
        first_page.effective_sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Descending,
        });
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &first_page, None).unwrap());
        let old_column = state.column_identity_at(0).unwrap().to_owned();
        let selected = state.row_identity_at(0).unwrap().to_owned();
        state
            .table_state_mut()
            .set_column_width(old_column.clone(), 240.0);
        state.table_state_mut().select(selected.clone());
        assert_eq!(
            state.table_state().sort(),
            Some((old_column.as_str(), SortDir::Descending))
        );

        let mut changed_schema = first_page;
        changed_schema.schema_generation += 1;
        changed_schema.effective_sort = None;
        state.install_page(prepare_page("profile/db/table", &changed_schema, None).unwrap());

        assert_eq!(state.table_state().selected_len(), 0);
        assert_eq!(state.table_state().cursor(), None);
        assert_eq!(state.table_state().sort(), None);
        assert_eq!(state.table_state().column_width(&old_column), None);
        assert_ne!(state.column_identity_at(0), Some(old_column.as_str()));
    }

    #[test]
    fn page_chunk_types_decode_without_coercing_decimal_or_binary_values() {
        let columns = [
            ("enabled", "boolean"),
            ("large_unsigned", "bigint unsigned"),
            ("ratio", "double"),
            ("amount", "decimal(10,2)"),
            ("created_on", "date"),
            ("payload", "blob"),
            ("details", "json"),
        ]
        .into_iter()
        .map(|(name, data_type)| TableColumnRecord {
            name: name.into(),
            data_type: data_type.into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        })
        .collect();
        let chunk =
            |kind, int64_values, float64_values, string_values, binary_values| ColumnChunk {
                kind,
                null_bitmap: vec![],
                int64_values,
                float64_values,
                string_values,
                binary_values,
                truncated_bitmap: vec![],
            };
        let page = TablePageRecord {
            columns: Some(columns),
            column_chunks: vec![
                chunk(ColumnKind::Boolean, vec![1], vec![], vec![], vec![]),
                chunk(
                    ColumnKind::UnsignedInteger,
                    vec![i64::MIN],
                    vec![],
                    vec![],
                    vec![],
                ),
                chunk(
                    ColumnKind::FloatingPoint,
                    vec![],
                    vec![1.25],
                    vec![],
                    vec![],
                ),
                chunk(
                    ColumnKind::Decimal,
                    vec![],
                    vec![],
                    vec!["001.20".into()],
                    vec![],
                ),
                chunk(
                    ColumnKind::Date,
                    vec![],
                    vec![],
                    vec!["2026-11-07".into()],
                    vec![],
                ),
                chunk(
                    ColumnKind::Bytes,
                    vec![],
                    vec![],
                    vec![],
                    vec![vec![0, 255]],
                ),
                chunk(
                    ColumnKind::Json,
                    vec![],
                    vec![],
                    vec![r#"{"x":1}"#.into()],
                    vec![],
                ),
            ],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 7,
            schema_generation: 7,
            effective_sort: None,
        };

        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &page, None).unwrap());

        assert_eq!(state.raw_cell_value(0, 0), Some("1"));
        assert_eq!(state.raw_cell_value(0, 1), Some("9223372036854775808"));
        assert_eq!(state.raw_cell_value(0, 2), Some("1.25"));
        assert_eq!(state.raw_cell_value(0, 3), Some("001.20"));
        assert_eq!(state.raw_cell_value(0, 4), Some("2026-11-07"));
        assert_eq!(state.raw_cell_value(0, 5), Some("0x00ff"));
        assert_eq!(state.raw_cell_value(0, 6), Some(r#"{"x":1}"#));
    }

    struct CellActivationState {
        grid: GridState,
        opened: Vec<(usize, usize)>,
        header_sorts: Vec<(String, HeaderSortScope, SortDir)>,
    }

    impl GridStateAccess for CellActivationState {
        fn grid_state(&self) -> &GridState {
            &self.grid
        }

        fn grid_state_mut(&mut self) -> &mut GridState {
            &mut self.grid
        }
    }

    fn record_open(state: &mut CellActivationState, row: usize, column: usize, _: &mut Tx) {
        state.opened.push((row, column));
    }

    fn record_header_sort(
        state: &mut CellActivationState,
        column: &str,
        scope: HeaderSortScope,
        direction: SortDir,
        _: &mut Tx,
    ) {
        state
            .header_sorts
            .push((column.to_owned(), scope, direction));
    }

    #[derive(Default)]
    struct TimestampHeaderState {
        grid: GridState,
        actions: Vec<(String, HeaderTimestampContext, HeaderTimestampAction)>,
    }

    impl GridStateAccess for TimestampHeaderState {
        fn grid_state(&self) -> &GridState {
            &self.grid
        }

        fn grid_state_mut(&mut self) -> &mut GridState {
            &mut self.grid
        }
    }

    fn timestamp_header_options(
        state: &TimestampHeaderState,
        column: &str,
    ) -> Option<HeaderTimestampOptions> {
        let metadata = state
            .grid
            .column_metadata()
            .into_iter()
            .find(|metadata| metadata.name == column)?;
        crate::timestamp_host::is_timestamp_type(&metadata.data_type).then_some(
            HeaderTimestampOptions {
                mode: crate::settings::TimestampDisplayMode::Utc,
                use_global_default: false,
                context: HeaderTimestampContext {
                    profile_id: "profile-a".into(),
                    database: "tenant-a".into(),
                    table: "events".into(),
                    tab_id: "tab-a".into(),
                    page_generation: 5,
                    schema_generation: 7,
                },
            },
        )
    }

    fn record_timestamp_header_action(
        state: &mut TimestampHeaderState,
        column: &str,
        context: &HeaderTimestampContext,
        action: HeaderTimestampAction,
        _: &mut Tx,
    ) {
        state
            .actions
            .push((column.to_owned(), context.clone(), action));
    }

    fn timestamp_header_view(
        state: &TimestampHeaderState,
        cx: &mut rune::Cx<TimestampHeaderState>,
    ) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        build_with_header_menu_actions_and_timestamps(
            state,
            &kit,
            |_, _, _, _| {},
            None,
            None,
            None,
            None,
            None,
            Some(timestamp_header_options),
            Some(record_timestamp_header_action),
        )
    }

    fn activation_view(state: &CellActivationState, cx: &mut rune::Cx<CellActivationState>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        build_with_header_menu_actions(
            state,
            &kit,
            |_, _, _, _| {},
            None,
            None,
            Some(record_open),
            None,
            Some(record_header_sort),
        )
    }

    struct CellMenuState {
        grid: GridState,
        intents: Vec<(cell_menu::CellTarget, cell_menu::CellMenuIntent)>,
    }

    impl GridStateAccess for CellMenuState {
        fn grid_state(&self) -> &GridState {
            &self.grid
        }

        fn grid_state_mut(&mut self) -> &mut GridState {
            &mut self.grid
        }
    }

    fn record_cell_intent(
        state: &mut CellMenuState,
        target: cell_menu::CellTarget,
        intent: cell_menu::CellMenuIntent,
        _: &mut Tx,
    ) {
        state.intents.push((target, intent));
    }

    fn cell_menu_view(state: &CellMenuState, cx: &mut rune::Cx<CellMenuState>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        build_with_cell_menu_actions(
            state,
            &kit,
            |_, _, _, _| {},
            None,
            None,
            None,
            Some(record_cell_intent),
        )
    }

    fn open_cell_menu(
        runtime: &mut rune::Runtime<CellMenuState>,
        column_id: &str,
    ) -> Vec<rune::ElementInfo> {
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(column_id))
            .max_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("cell exists in requested schema column");
        let point = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.secondary_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.elements()
    }

    fn choose_menu_item(runtime: &mut rune::Runtime<CellMenuState>, label: &str) {
        let item = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "menuitem" && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("menu item {label:?} is mounted"));
        let point = (item.rect[0] + 30.0, item.rect[1] + item.rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
    }

    #[test]
    fn cell_with_cr_lf_tab_renders_single_line_at_standard_row_height() {
        let page = text_page(
            &[Some("plain row"), Some("first\nsecond\r\nthird\tfourth")],
            &[],
            0,
        );
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/notes", &page, None).unwrap());
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let plain = elements
            .iter()
            .find(|element| element.text.as_deref() == Some("plain row"))
            .expect("plain single-line cell is rendered");
        let multiline = elements
            .iter()
            .find(|element| {
                element
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("first"))
            })
            .expect("cell with embedded control characters is rendered");
        let shown = multiline.text.as_deref().unwrap();
        assert!(
            !shown.contains('\n') && !shown.contains('\r'),
            "cell must render on one line, got {shown:?}"
        );
        assert_eq!(
            multiline.rect[3], plain.rect[3],
            "control characters must not grow the row height"
        );
    }

    #[test]
    fn cell_menu_offers_every_row_copy_format() {
        let mut page = activation_page();
        if let Some(chunk) = page.column_chunks.get_mut(0) {
            chunk.null_bitmap = vec![0b10];
        }
        if let Some(chunk) = page.column_chunks.get_mut(1) {
            chunk.string_values = vec!["first row".into(), "a|b\\c\nx\r\ny".into()];
        }
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        let elements = open_cell_menu(&mut runtime, &column_id);
        for label in [
            "Copy row as",
            "JSON",
            "Markdown",
            "CSV",
            "JSON Lines",
            "SQL INSERT",
        ] {
            assert!(
                elements
                    .iter()
                    .any(|element| element.role == "menuitem"
                        && element.label.as_deref() == Some(label)),
                "the cell menu offers {label}"
            );
        }
        choose_menu_item(&mut runtime, "Markdown");
        assert_eq!(
            runtime
                .state
                .intents
                .iter()
                .map(|(_, intent)| *intent)
                .collect::<Vec<_>>(),
            vec![cell_menu::CellMenuIntent::CopyRowAs(
                TypedExportFormat::Markdown
            )],
            "the host owns the row copy"
        );
        assert_eq!(clipboard.text().as_deref(), None);
    }

    fn activation_page() -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![
                TableColumnRecord {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    nullable: false,
                    column_key: "PRI".into(),
                    is_auto_increment: false,
                },
                TableColumnRecord {
                    name: "note".into(),
                    data_type: "text".into(),
                    nullable: true,
                    column_key: String::new(),
                    is_auto_increment: false,
                },
            ]),
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::SignedInteger,
                    null_bitmap: vec![],
                    int64_values: vec![11, 29],
                    float64_values: vec![],
                    string_values: vec![],
                    binary_values: vec![],
                    truncated_bitmap: vec![],
                },
                ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: vec![],
                    int64_values: vec![],
                    float64_values: vec![],
                    string_values: vec!["first row".into(), "second row".into()],
                    binary_values: vec![],
                    truncated_bitmap: vec![],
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
            schema_generation: 7,
            effective_sort: None,
        }
    }

    #[test]
    fn multi_column_copy_uses_source_row_and_preserves_null_and_types() {
        let mut fixture = activation_page();
        fixture.column_chunks[1].null_bitmap = vec![0b10];
        fixture.column_chunks[1].string_values = vec!["first row".into()];
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &fixture, None).unwrap());
        state.install_local_sort_result(Some((
            "profile/db/table".into(),
            "id".into(),
            SortDir::Descending,
            vec![1, 0],
        )));
        let row = state.row_identity_at(1).unwrap().to_owned();
        state.table_state_mut().select(row);
        assert_eq!(state.selected_rows_csv().unwrap(), "id,note\r\n29,\r\n");
        assert_eq!(
            state.selected_rows_json().unwrap(),
            r#"[{"id":29,"note":null}]"#
        );
        state.select_column(0);
        assert_eq!(state.export_column_scope(), Some(vec![0]));
        assert_eq!(state.selected_rows_json().unwrap(), r#"[{"id":29}]"#);
    }

    #[test]
    fn hidden_columns_are_per_grid_process_lifetime_and_reset_on_a_new_grid() {
        let mut first = GridState::default();
        first.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let mut second = GridState::default();
        second.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());

        assert_eq!(first.visible_column_count(), 2);
        assert!(!first.is_column_hidden("note"));
        first.toggle_column_hidden("note");
        assert!(first.is_column_hidden("note"));
        assert_eq!(first.hidden_column_count(), 1);
        assert_eq!(first.visible_column_count(), 1);

        // Another tab's grid is unaffected; a fresh grid starts wide open.
        assert!(!second.is_column_hidden("note"));
        assert_eq!(second.visible_column_count(), 2);
        let fresh = GridState::default();
        assert_eq!(fresh.hidden_column_count(), 0);

        // Hiding is idempotent per toggle and survives a page refresh in place.
        first.toggle_column_hidden("note");
        assert!(!first.is_column_hidden("note"));
        first.toggle_column_hidden("note");
        first.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        assert!(first.is_column_hidden("note"));
        first.show_all_columns();
        assert_eq!(first.hidden_column_count(), 0);
        assert_eq!(first.visible_column_count(), 2);
    }

    #[test]
    fn hidden_columns_stay_in_copy_export_and_inspector() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let row = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(row);
        state.toggle_column_hidden("note");
        assert!(state.is_column_hidden("note"));

        assert_eq!(
            state.selected_rows_csv().unwrap(),
            "id,note\r\n11,first row\r\n"
        );
        assert_eq!(
            state.selected_rows_json().unwrap(),
            r#"[{"id":11,"note":"first row"}]"#
        );
        let snapshot = state.selected_export_snapshot("table").unwrap().0;
        assert_eq!(snapshot.columns.len(), 2);

        let inspected = inspector::inspect_row(&state, 0).unwrap();
        assert_eq!(inspected.cells.len(), 2);
        assert!(inspected
            .cells
            .iter()
            .any(|cell| cell.column_name == "note"));
    }

    #[test]
    fn hiding_the_only_hit_column_clears_find_and_showing_it_restores() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        state.set_find_query("first".into());
        assert_eq!(state.find_count(), 1);
        assert_eq!(state.visible_row_count(), 1);
        assert!(state.find_hit(0, 1));
        assert_eq!(state.find_count_text(), "1 / 1");

        state.toggle_column_hidden("note");
        assert_eq!(state.find_count(), 0);
        assert_eq!(state.visible_row_count(), 0);
        assert!(!state.find_hit(0, 1), "a hidden cell cannot be highlighted");
        assert_eq!(state.find_count_text(), "0 / 0");
        assert!(state.visible_to_source.is_empty());

        state.show_all_columns();
        assert_eq!(state.find_count(), 1);
        assert_eq!(state.visible_row_count(), 1);
        assert!(state.find_hit(0, 1));
        assert_eq!(state.find_count_text(), "1 / 1");
    }

    #[test]
    fn find_query_while_a_column_is_hidden_ignores_its_cells_but_copy_does_not() {
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        state.toggle_column_hidden("note");

        state.set_find_query("first".into());
        assert_eq!(
            state.find_count(),
            0,
            "the sole hit lives in a hidden column"
        );
        state.set_find_query("11".into());
        assert_eq!(state.find_count(), 1);
        assert!(state.find_hit(0, 0));

        let row = state.row_identity_at(0).unwrap().to_owned();
        state.table_state_mut().select(row);
        assert!(
            state.selected_rows_csv().unwrap().contains("first row"),
            "hiding is presentation-only for copy/export"
        );
    }

    #[test]
    fn pasteboard_forms_keep_plain_csv_bytes_and_add_tsv_and_html() {
        let mut fixture = activation_page();
        fixture.column_chunks[1].null_bitmap = vec![0b10];
        fixture.column_chunks[1].string_values = vec!["first row".into()];
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &fixture, None).unwrap());
        let row = state.row_identity_at(1).unwrap().to_owned();
        state.table_state_mut().select(row);

        let forms = state.selected_rows_pasteboard_forms().unwrap();
        assert_eq!(forms.string, state.selected_rows_csv().unwrap());
        assert_eq!(forms.tabular_text, "id\tnote\r\n29\t\r\n");
        assert_eq!(
            forms.html,
            "<table><tr><th>id</th><th>note</th></tr><tr><td>29</td><td></td></tr></table>"
        );
    }

    #[test]
    fn pasteboard_forms_reject_empty_selection_and_truncated_preview() {
        let state = GridState::default();
        assert_eq!(
            state.selected_rows_pasteboard_forms().unwrap_err(),
            ExportError::EmptySelection
        );

        let mut fixture = activation_page();
        fixture.column_chunks[0].truncated_bitmap = vec![0b10];
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &fixture, None).unwrap());
        let row = state.row_identity_at(1).unwrap().to_owned();
        state.table_state_mut().select(row);
        assert_eq!(
            state.selected_rows_pasteboard_forms().unwrap_err(),
            ExportError::TruncatedPreview
        );
    }

    #[test]
    fn installing_a_fetched_full_value_clears_only_that_preview() {
        let mut fixture = activation_page();
        fixture.column_chunks[0].truncated_bitmap = vec![0b10];
        let mut state = GridState::default();
        state.install_page(prepare_page("profile/db/table", &fixture, None).unwrap());
        let row = state.row_identity_at(1).unwrap().to_owned();
        state.table_state_mut().select(row);
        assert_eq!(state.truncated_cells_in_rows(&[1]), vec![(1, 0)]);
        assert_eq!(
            state.selected_rows_csv().unwrap_err(),
            ExportError::TruncatedPreview
        );

        state.install_full_cell_value(1, 0, Some("29".into()));

        assert!(state.truncated_cells_in_rows(&[1]).is_empty());
        assert!(!state.cell_is_truncated(1, 0));
        assert_eq!(state.raw_cell_value(1, 0), Some("29"));
        assert_eq!(
            state.selected_rows_csv().unwrap(),
            "id,note\r\n29,second row\r\n"
        );
    }

    #[test]
    fn cell_activation_uses_double_press_source_row_and_non_first_column() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 300.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);

        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&column_id))
            .max_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("second row's non-first grid cell is rendered");
        let (x, y) = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);

        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert!(
            runtime.state.opened.is_empty(),
            "single click must not activate a cell"
        );
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);

        for _ in 0..12 {
            runtime.frame(1.0 / 120.0);
        }
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert_eq!(runtime.state.opened, [(1, 1)]);
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);
        assert_eq!(runtime.state.grid.raw_cell_value(1, 1), Some("second row"));
    }

    #[test]
    fn secondary_click_non_first_column_dispatches_exact_typed_target() {
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        let elements = open_cell_menu(&mut runtime, &column_id);
        assert!(elements.iter().any(|element| {
            element.role == "menuitem" && element.label.as_deref() == Some("Copy as filter clause")
        }));
        choose_menu_item(&mut runtime, "Copy as filter clause");
        let (target, intent) = &runtime.state.intents[0];
        assert_eq!(*intent, cell_menu::CellMenuIntent::CopyFilterClause);
        assert_eq!(target.source_row, 1);
        assert_eq!(target.schema_column, 1);
        assert_eq!(target.column_identity, column_id);
        assert_eq!(target.column_name, "note");
        assert_eq!(
            target.value,
            cell_menu::CellValue::Complete("second row".into())
        );
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);
    }

    #[test]
    fn secondary_click_target_maps_through_local_sort_and_find() {
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        state.grid.set_local_sort_enabled(true);
        assert!(state.grid.apply_local_sort("id", SortDir::Descending));
        state.grid.set_find_query("second".into());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        open_cell_menu(&mut runtime, &column_id);
        choose_menu_item(&mut runtime, "Filter = value");
        let (target, intent) = &runtime.state.intents[0];
        assert_eq!(target.source_row, 1);
        assert_eq!(target.schema_column, 1);
        assert_eq!(
            target.value,
            cell_menu::CellValue::Complete("second row".into())
        );
        assert_eq!(
            *intent,
            cell_menu::CellMenuIntent::Filter(crate::filter_editor::FilterOperator::Equal)
        );
    }

    #[test]
    fn exact_cell_double_click_dispatches_open_intent_with_source_target() {
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&column_id))
            .max_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("second row in the non-first column is mounted");
        let point = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        for _ in 0..12 {
            runtime.frame(1.0 / 120.0);
        }
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);

        let (target, intent) = &runtime.state.intents[0];
        assert_eq!(*intent, cell_menu::CellMenuIntent::Open);
        assert_eq!((target.source_row, target.schema_column), (1, 1));
        assert_eq!(
            target.value,
            cell_menu::CellValue::Complete("second row".into())
        );
    }

    #[test]
    fn cell_menu_targets_keep_null_and_text_null_distinct_and_drop_truncated_preview() {
        let mut grid = GridState::default();
        grid.install_page(
            prepare_page(
                "profile/db/table",
                &text_page(&[None, Some("NULL"), Some("partial")], &[0b0000_0010], 0),
                None,
            )
            .unwrap(),
        );
        assert_eq!(
            cell_menu::target_at(&grid, 0, 0).unwrap().value,
            cell_menu::CellValue::Null
        );
        assert_eq!(
            cell_menu::target_at(&grid, 1, 0).unwrap().value,
            cell_menu::CellValue::Complete("NULL".into())
        );
        let target = cell_menu::target_at(&grid, 2, 0).unwrap();
        assert_eq!(target.value, cell_menu::CellValue::Truncated);
        assert!(cell_menu::actions_for_target(&target)
            .contains(&cell_menu::CellMenuIntent::CopyFilterClause));
    }

    #[test]
    fn truncated_menu_dispatches_resolution_intent_without_preview() {
        let mut page = activation_page();
        page.column_chunks[1].truncated_bitmap = vec![0b0000_0010];
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            cell_menu_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        open_cell_menu(&mut runtime, &column_id);
        choose_menu_item(&mut runtime, "Copy as filter clause");
        let (target, intent) = &runtime.state.intents[0];
        assert_eq!(*intent, cell_menu::CellMenuIntent::CopyFilterClause);
        assert_eq!(target.source_row, 1);
        assert_eq!(target.value, cell_menu::CellValue::Truncated);
    }

    #[test]
    fn grid_keeps_its_semantic_focus_key_when_no_overlay_is_open() {
        let mut state = CellMenuState {
            grid: GridState::default(),
            intents: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let mut runtime = rune::Runtime::new(
            state,
            |state, cx| cell_menu_view(state, cx).key("browse-grid"),
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        assert!(runtime.elements().iter().any(|element| {
            element.role == "grid" && element.key.as_deref() == Some("browse-grid")
        }));
    }

    #[test]
    fn mounted_cell_menu_renders_png_and_accessibility_tree_at_shell_sizes() {
        use rune::tooling::{headless, Args};

        let output =
            std::env::temp_dir().join(format!("mydbms-grid-cell-menu-{}", std::process::id()));
        std::fs::create_dir_all(&output).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let png = output.join(format!("{width}x{height}.png"));
            let tree = output.join(format!("{width}x{height}.json"));
            let args = Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "Database cell menu",
                (width as f32, height as f32),
                || {
                    let mut state = CellMenuState {
                        grid: GridState::default(),
                        intents: Vec::new(),
                    };
                    state.grid.install_page(
                        prepare_page("profile/db/table", &activation_page(), None).unwrap(),
                    );
                    let target = cell_menu::target_at(&state.grid, 1, 1).unwrap();
                    state.grid.cell_menu = Some((target, (180.0, 120.0)));
                    state
                },
                cell_menu_view,
            );
            headless(rune::App::new(spec).windowless(), args);
            let image = std::fs::read(&png).expect("cell-menu PNG");
            assert_eq!(&image[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(image[16..20].try_into().unwrap()), width);
            assert_eq!(
                u32::from_be_bytes(image[20..24].try_into().unwrap()),
                height
            );
            let tree = std::fs::read_to_string(tree).expect("cell-menu element tree");
            assert!(tree.contains("Copy as filter clause"), "{tree}");
            assert!(tree.contains("Add to scratchpad"), "{tree}");
        }
    }

    #[test]
    fn mounted_header_menu_renders_png_and_accessibility_tree_at_shell_sizes() {
        use rune::tooling::{headless, Args};

        let output = std::env::temp_dir().join(format!(
            "mydbms-grid-timestamp-header-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&output).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let png = output.join(format!("{width}x{height}.png"));
            let tree = output.join(format!("{width}x{height}.json"));
            let args = Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "Timestamp column menu",
                (width as f32, height as f32),
                || {
                    let mut page = activation_page();
                    page.columns.as_mut().unwrap()[1].data_type = "DATETIME".into();
                    let mut state = TimestampHeaderState {
                        grid: GridState::default(),
                        actions: Vec::new(),
                    };
                    state
                        .grid
                        .install_page(prepare_page("profile/db/table", &page, None).unwrap());
                    state.grid.header_menu = Some((1, (180.0, 70.0)));
                    state
                },
                timestamp_header_view,
            );
            headless(rune::App::new(spec).windowless(), args);
            let image = std::fs::read(&png).expect("header-menu PNG");
            assert_eq!(&image[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(image[16..20].try_into().unwrap()), width);
            assert_eq!(
                u32::from_be_bytes(image[20..24].try_into().unwrap()),
                height
            );
            let tree = std::fs::read_to_string(tree).expect("header-menu accessibility tree");
            assert!(tree.contains("Sort Database Ascending"), "{tree}");
            assert!(tree.contains("Sort Current Page Descending"), "{tree}");
            assert!(tree.contains("Select Column"), "{tree}");
            assert!(tree.contains("Copy Column Name"), "{tree}");
            assert!(tree.contains("Timestamp display (UTC)"), "{tree}");
            assert!(tree.contains("Use global default"), "{tree}");
        }
    }

    // Synthetic shell with both a sidebar and an open inspector. No private state.
    fn scrolling_shell(state: &CellActivationState, cx: &mut rune::Cx<CellActivationState>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        rune::col()
            .w_full()
            .h_full()
            .child(el().h(76.0).w_full().child(text("Synthetic database")))
            .child(
                rune::row()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(el().w(180.0).h_full().child(text("Tables")))
                    .child(
                        horizontal_scroll(
                            "browse-grid",
                            state,
                            activation_view(state, cx),
                            false,
                            &kit,
                        )
                        .grow(1.0)
                        .min_w(0.0)
                        .h_full(),
                    )
                    .child(el().w(240.0).h_full().child(text("Inspector"))),
            )
    }

    fn wide_scrolling_state() -> CellActivationState {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        let mut page = activation_page();
        for i in 2..12 {
            let mut column = page.columns.as_ref().unwrap()[1].clone();
            column.name = format!("column_{i}");
            page.columns.as_mut().unwrap().push(column);
            page.column_chunks.push(page.column_chunks[1].clone());
        }
        page.column_count = 12;
        state
            .grid
            .install_page(prepare_page("synthetic/db/table", &page, None).unwrap());
        for i in 2..100 {
            let mut row = state.grid.rows[1].clone();
            row.id = format!("synthetic-row-{i}");
            state.grid.rows.push(row);
        }
        state
    }

    #[test]
    fn native_two_axis_wheel_reaches_last_column_and_header_menu_tracks_press() {
        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            for scale in [1.0, 2.0] {
                let mut rt = rune::Runtime::new(
                    wide_scrolling_state(),
                    scrolling_shell,
                    (width, height),
                    rune::Env::new(true, scale),
                );
                rt.frame(0.0);
                let last = rt.state.grid.column_identity_at(11).unwrap().to_owned();
                let header = |rt: &rune::Runtime<CellActivationState>| {
                    rt.elements()
                        .into_iter()
                        .find(|e| e.role == "columnheader" && e.key.as_deref() == Some(&last))
                        .unwrap()
                };
                assert!(header(&rt).rect[0] > width, "last starts offscreen");
                // Same precise, phased two-axis entry point used by native MouseWheel dispatch.
                rt.wheel_event(
                    rune::WheelEvent::new(-10000.0, -2.0)
                        .at(260.0, 190.0)
                        .precise(true)
                        .phase(rune::GesturePhase::Began),
                );
                rt.frame(1.0 / 120.0);
                rt.wheel_ended();
                for _ in 0..4 {
                    rt.frame(1.0 / 120.0);
                }
                let h = header(&rt);
                assert!(
                    h.rect[0] >= 180.0 && h.rect[0] + h.rect[2] <= width - 240.0 + 1.0,
                    "last column must be reachable: {:?}, width={width}, grids={:?}",
                    h.rect,
                    rt.elements()
                        .iter()
                        .filter(|e| e.role == "grid")
                        .map(|e| &e.rect)
                        .collect::<Vec<_>>()
                );
                let point = (h.rect[0] + 24.0, h.rect[1] + 15.0);
                rt.secondary_down(point.0, point.1);
                rt.secondary_up(point.0, point.1);
                for _ in 0..4 {
                    rt.frame(1.0 / 120.0);
                }
                assert_eq!(rt.state.grid.header_menu.as_ref().map(|m| m.0), Some(11));
                let menu = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.role == "menu")
                    .unwrap();
                assert!(
                    (menu.rect[0] - point.0).abs() < 2.0 && (menu.rect[1] - point.1).abs() < 2.0,
                    "menu {:?} must start at press {:?} (scale={scale})",
                    menu.rect,
                    point
                );
                assert_eq!(
                    header(&rt).rect,
                    h.rect,
                    "opening the menu retains horizontal position"
                );
                rt.update(|s, _| s.grid.header_menu = None);
                rt.frame(1.0 / 120.0);
                assert_eq!(
                    header(&rt).rect,
                    h.rect,
                    "closing the menu retains horizontal position"
                );
                rt.frame(1.0 / 120.0);
                rt.wheel_event(
                    rune::WheelEvent::new(0.0, -1000.0)
                        .at(260.0, 190.0)
                        .precise(true)
                        .phase(rune::GesturePhase::Began),
                );
                for _ in 0..4 {
                    rt.frame(1.0 / 120.0);
                }
                assert!(
                    rt.elements()
                        .iter()
                        .any(|e| e.key.as_deref() == Some("synthetic-row-40")),
                    "vertical body still scrolls and virtualizes rows"
                );
                assert_eq!(rt.state.grid.visible_source_row(40), Some(40));
                assert_eq!(rt.state.grid.table.sort(), None);
                assert!(rt.state.grid.table.column_width(&last).is_none());
            }
        }
    }

    // A trackpad sends a long run of small, precise, two-axis deltas whose horizontal part
    // dominates. Each one must move the grid's own horizontal viewport by its own dx, leave
    // the vertical position alone, and keep the header over its body cells.
    #[test]
    fn small_horizontal_dominant_wheel_deltas_scroll_progressively_and_keep_header_alignment() {
        // `WheelEvent` carries logical points: the window layer divides winit's physical
        // delta by the scale before dispatch, so this covers grid scrolling and hit targets
        // at both scales, not that conversion.
        const STEP: (f32, f32) = (-12.0, -3.0);
        const STEPS: usize = 8;
        for scale in [1.0, 2.0] {
            let (width, height) = (900.0, 620.0);
            let mut rt = rune::Runtime::new(
                wide_scrolling_state(),
                scrolling_shell,
                (width, height),
                rune::Env::new(true, scale),
            );
            rt.frame(0.0);
            let anchor = rt.state.grid.column_identity_at(2).unwrap().to_owned();
            let row = "synthetic-row-2";
            let header = |rt: &rune::Runtime<CellActivationState>, id: &str| {
                rt.elements()
                    .into_iter()
                    .find(|e| e.role == "columnheader" && e.key.as_deref() == Some(id))
                    .map(|e| e.rect)
                    .unwrap_or_else(|| panic!("header {id} mounted at scale {scale}"))
            };
            let cell = |rt: &rune::Runtime<CellActivationState>, id: &str| {
                rt.elements()
                    .into_iter()
                    .find(|e| {
                        e.role == "gridcell"
                            && e.key.as_deref() == Some(id)
                            && e.path.contains(&format!("{row}/"))
                    })
                    .map(|e| e.rect)
                    .unwrap_or_else(|| panic!("{id} cell of {row} mounted at scale {scale}"))
            };
            let origin = header(&rt, &anchor);
            let origin_cell = cell(&rt, &anchor);
            assert_eq!(
                origin_cell[0], origin[0],
                "header {origin:?} sits over cell {origin_cell:?} before scrolling (scale={scale})"
            );
            rt.wheel_event(
                rune::WheelEvent::new(STEP.0, STEP.1)
                    .at(260.0, 190.0)
                    .precise(true)
                    .phase(rune::GesturePhase::Began),
            );
            rt.frame(1.0 / 120.0);
            let mut previous = header(&rt, &anchor)[0];
            assert_eq!(
                previous - origin[0],
                STEP.0,
                "gesture start scrolls one small horizontal step (scale={scale}): {origin:?}"
            );
            for moved in 1..STEPS {
                rt.wheel_event(
                    rune::WheelEvent::new(STEP.0, STEP.1)
                        .at(260.0, 190.0)
                        .precise(true)
                        .phase(rune::GesturePhase::Moved),
                );
                rt.frame(1.0 / 120.0);
                let current = header(&rt, &anchor)[0];
                assert_eq!(
                    current - previous,
                    STEP.0,
                    "delta {moved} scrolls one small step, not a jump (scale={scale})"
                );
                previous = current;
            }
            rt.wheel_event(
                rune::WheelEvent::new(0.0, 0.0)
                    .at(260.0, 190.0)
                    .precise(true)
                    .phase(rune::GesturePhase::Ended),
            );
            rt.frame(1.0 / 120.0);
            let end = header(&rt, &anchor);
            let end_cell = cell(&rt, &anchor);
            let expected = STEP.0 * STEPS as f32;
            assert_eq!(
                end[0] - origin[0],
                expected,
                "{STEPS} steps of {} add up to {expected} points (scale={scale}): {origin:?} -> {end:?}",
                STEP.0
            );
            assert_eq!(
                end_cell[0], end[0],
                "header {end:?} stays over cell {end_cell:?} after scrolling (scale={scale})"
            );
            assert_eq!(
                (end[1], end_cell[1]),
                (origin[1], origin_cell[1]),
                "a horizontal-dominant gesture leaves the vertical position alone (scale={scale})"
            );
            assert_eq!(
                rt.state.grid.visible_source_row(0),
                Some(0),
                "no row virtualization from a horizontal gesture (scale={scale})"
            );
            // Right-click inside the scrolled header resolves the drawn column.
            let inside = (end[0] + end[2] / 2.0, end[1] + end[3] / 2.0);
            rt.secondary_down(inside.0, inside.1);
            rt.secondary_up(inside.0, inside.1);
            rt.frame(1.0 / 120.0);
            assert_eq!(
                rt.state.grid.header_menu.as_ref().map(|m| m.0),
                Some(2),
                "header hit target follows the scrolled offset (scale={scale})"
            );
            rt.update(|s, _| s.grid.header_menu = None);
            rt.frame(1.0 / 120.0);
            assert!(
                end[0] >= 180.0 && end[0] + end[2] <= width - 240.0 + 1.0,
                "the scrolled header stays inside the grid viewport (scale={scale}): {:?}",
                end
            );
        }
    }

    // A trackpad sends a long run of small, precise, two-axis deltas whose horizontal part
    // dominates. Each one must move the grid's own horizontal viewport by its own dx, leave
    // the vertical position alone, and keep the header over its body cells.

    #[test]
    fn mounted_scrolled_grid_menu_captures_synthetic_shell_sizes() {
        use rune::tooling::{headless, Args};
        let output = std::env::temp_dir().join("mydbms-grid-scroll-regression");
        std::fs::create_dir_all(&output).unwrap();
        for (width, height) in [(900, 620), (1280, 800)] {
            let script = output.join(format!("{width}x{height}.script.json"));
            let png = output.join(format!("{width}x{height}.png"));
            let tree = output.join(format!("{width}x{height}.tree.json"));
            std::fs::write(
                &script,
                serde_json::to_vec(&serde_json::json!([
                    {"t":0.1,"type":"wheel","x":260,"y":190,"dx":-10000,"dy":-2,"phase":"began"},
                    {"t":0.2,"type":"wheel","x":260,"y":190,"phase":"ended"},
                    {"t":0.3,"type":"wheel","x":260,"y":190,"dx":0,"dy":-1000,"phase":"began"},
                    {"t":0.4,"type":"wheel","x":260,"y":190,"phase":"ended"},
                    {"t":0.6,"type":"secondary-click","x":width-436,"y":91}
                ]))
                .unwrap(),
            )
            .unwrap();
            let args = Args::parse_from(vec![
                "--snap".into(),
                png.to_string_lossy().into_owned(),
                "--tree".into(),
                tree.to_string_lossy().into_owned(),
                "--script".into(),
                script.to_string_lossy().into_owned(),
                "--at".into(),
                "1".into(),
                "--size".into(),
                format!("{width}x{height}"),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                "dark".into(),
            ]);
            headless(
                rune::App::new(rune::AppSpec::new(
                    "Synthetic scrolling grid",
                    (width as f32, height as f32),
                    wide_scrolling_state,
                    scrolling_shell,
                ))
                .windowless(),
                args,
            );
            let tree_text = std::fs::read_to_string(&tree).unwrap();
            assert!(
                tree_text.contains("Copy Column Name"),
                "native secondary event opened menu"
            );
            assert!(tree_text.contains("column_11"));
            assert!(
                tree_text.contains("synthetic-row-40"),
                "vertical wheel moved body"
            );
            let bytes = std::fs::read(png).unwrap();
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        }
        eprintln!("Synthetic scroll/menu artifacts: {}", output.display());
    }

    #[test]
    fn header_context_menu_copies_the_exact_clicked_non_first_column_name() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let exact_name = "résumé`quoted";
        state.grid.columns[1].name = exact_name.to_owned();
        let first_id = state.grid.column_identity_at(0).unwrap().to_owned();
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        state
            .grid
            .table
            .set_sort(first_id.clone(), SortDir::Ascending);
        state.grid.table.set_column_width(first_id.clone(), 245.0);
        state.grid.table.set_column_width(column_id.clone(), 287.0);
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        let header = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "columnheader" && element.key.as_deref() == Some(&column_id)
            })
            .expect("second column header is mounted");
        let (hx, hy) = (header.rect[0] + 40.0, header.rect[1] + header.rect[3] / 2.0);
        runtime.secondary_down(hx, hy);
        runtime.secondary_up(hx, hy);
        runtime.frame(1.0 / 120.0);

        assert!(
            runtime.elements().iter().any(|element| {
                element.role == "menuitem" && element.label.as_deref() == Some("Copy Column Name")
            }),
            "the actual header context menu is mounted"
        );
        assert_eq!(
            runtime.state.grid.table.sort(),
            Some((first_id.as_str(), SortDir::Ascending))
        );
        assert_eq!(
            runtime.state.grid.table.column_width(&column_id),
            Some(287.0)
        );

        let item = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "menuitem" && element.label.as_deref() == Some("Copy Column Name")
            })
            .expect("copy action is in the mounted menu");
        let (x, y) = (item.rect[0] + 30.0, item.rect[1] + item.rect[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(exact_name)
        );
        assert_eq!(
            runtime.state.grid.table.sort(),
            Some((first_id.as_str(), SortDir::Ascending))
        );
        assert_eq!(
            runtime.state.grid.table.column_width(&column_id),
            Some(287.0)
        );
    }

    fn native_type_menu_state() -> CellActivationState {
        let mut page = activation_page();
        if let Some(columns) = page.columns.as_mut() {
            columns[0].data_type = "bigint unsigned".into();
            columns[1].name = "time_created".into();
            columns[1].data_type = "datetime(6)".into();
        }
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &page, None).unwrap());
        state
    }

    fn menu_elements(runtime: &rune::Runtime<CellActivationState>) -> Vec<rune::ElementInfo> {
        runtime.elements()
    }

    fn find_type_label(elements: &[rune::ElementInfo], expected: &str) -> rune::ElementInfo {
        elements
            .iter()
            .find(|element| {
                element.text.as_deref() == Some(expected)
                    || element.label.as_deref() == Some(expected)
            })
            .unwrap_or_else(|| {
                panic!(
                    "header menu should show {expected:?}; visible text/labels={:?}",
                    elements
                        .iter()
                        .filter_map(|element| element.text.as_deref().or(element.label.as_deref()))
                        .collect::<Vec<_>>()
                )
            })
            .clone()
    }

    #[test]
    fn header_menu_shows_exact_native_type_label_first_and_not_selectable() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = native_type_menu_state();
            state.grid.header_menu = Some((1, (180.0, 70.0)));
            let mut runtime =
                rune::Runtime::new(state, activation_view, size, rune::Env::new(false, 1.0));
            runtime.frame(0.0);

            let elements = menu_elements(&runtime);
            let label = find_type_label(&elements, "time_created · datetime(6)");
            assert!(
                !matches!(label.role, "menuitem" | "menuitemcheckbox"),
                "the native type line must not be a selectable menu item"
            );
            let first_sort = elements
                .iter()
                .find(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some("Sort Database Ascending")
                })
                .expect("sort entry is mounted");
            assert!(
                label.rect[1] < first_sort.rect[1],
                "the type label must precede every selectable entry"
            );

            let sort_labels: Vec<&str> = elements
                .iter()
                .filter(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref().is_some_and(|label| {
                            label.starts_with("Sort ") || label == "Clear Sort"
                        })
                })
                .filter_map(|element| element.label.as_deref())
                .collect();
            assert_eq!(
                sort_labels,
                vec![
                    "Sort Database Ascending",
                    "Sort Database Descending",
                    "Sort Current Page Ascending",
                    "Sort Current Page Descending",
                    "Clear Sort",
                ],
                "exactly five selectable sort entries remain"
            );

            let clipboard = rune::clipboard::memory();
            runtime.use_clipboard(&clipboard);
            let copy = elements
                .iter()
                .find(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some("Copy Column Name")
                })
                .expect("Copy Column Name is mounted");
            let (x, y) = (copy.rect[0] + 30.0, copy.rect[1] + copy.rect[3] / 2.0);
            runtime.pointer_down(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 120.0);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some("time_created")
            );
        }
    }

    #[test]
    fn header_menu_type_label_uses_unmodified_bigint_unsigned_type() {
        let mut state = native_type_menu_state();
        state.grid.header_menu = Some((0, (80.0, 70.0)));
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let label = find_type_label(&menu_elements(&runtime), "id · bigint unsigned");
        assert!(!matches!(label.role, "menuitem" | "menuitemcheckbox"));

        let (x, y) = (label.rect[0] + 20.0, label.rect[1] + label.rect[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert!(
            runtime.state.header_sorts.is_empty(),
            "pressing the type label must not trigger a sort"
        );
    }

    #[test]
    fn default_header_menu_has_no_secondary_sort_control() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = native_type_menu_state();
            state.grid.header_menu = Some((1, (180.0, 70.0)));
            let mut runtime =
                rune::Runtime::new(state, activation_view, size, rune::Env::new(false, 1.0));
            runtime.frame(0.0);
            let elements = menu_elements(&runtime);
            assert!(
                elements
                    .iter()
                    .all(|element| element.label.as_deref() != Some("Add Secondary Sort")),
                "opt-in secondary control must be absent in default mode at {size:?}"
            );
            assert!(
                elements
                    .iter()
                    .all(|element| element.label.as_deref() != Some("Ascending")),
                "secondary direction entries must be absent in default mode at {size:?}"
            );
        }
    }

    #[test]
    fn secondary_sort_submenu_dispatches_secondary_database_scope() {
        let mut state = native_type_menu_state();
        state.grid.database_sort = Some(("id".into(), SortDir::Ascending));
        state.grid.set_database_sort_keys(vec![
            ("id".into(), SortDir::Ascending),
            ("time_created".into(), SortDir::Descending),
        ]);
        state.grid.header_menu = Some((1, (180.0, 70.0)));
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (1280.0, 800.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let elements = menu_elements(&runtime);
        assert!(
            elements
                .iter()
                .any(|element| element.label.as_deref() == Some("Add Secondary Sort")),
            "the opt-in control appears once a database sort exists"
        );
        let ascending = elements
            .iter()
            .find(|element| {
                (element.role == "menuitem" || element.role == "menuitemcheckbox")
                    && element.label.as_deref() == Some("Ascending")
            })
            .expect("secondary direction entry is mounted");
        let (x, y) = (
            ascending.rect[0] + 30.0,
            ascending.rect[1] + ascending.rect[3] / 2.0,
        );
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert_eq!(
            runtime.state.header_sorts,
            vec![(
                "time_created".to_owned(),
                HeaderSortScope::SecondaryDatabase,
                SortDir::Ascending
            )]
        );
    }

    #[test]
    fn header_shows_sort_priority_only_with_multiple_keys() {
        let page = activation_page();
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &page, None).unwrap());
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (1280.0, 800.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        assert!(
            runtime.elements().iter().all(|element| !element
                .text
                .as_deref()
                .unwrap_or_default()
                .contains("[1]")),
            "single-sort mode keeps the original header labels"
        );

        runtime.update(|state, _| {
            state.grid.set_database_sort_keys(vec![
                ("id".into(), SortDir::Ascending),
                ("note".into(), SortDir::Descending),
            ]);
        });
        runtime.frame(0.0);
        let labels: Vec<String> = runtime
            .elements()
            .iter()
            .filter_map(|element| element.text.clone())
            .collect();
        assert!(
            labels.iter().any(|label| label.contains("id  [1]")),
            "primary header shows priority 1; labels={labels:?}"
        );
        assert!(
            labels.iter().any(|label| label.contains("note  [2]")),
            "secondary header shows priority 2; labels={labels:?}"
        );
    }

    fn long_value_page(value: &str) -> TablePageRecord {
        let mut page = activation_page();
        if let Some(chunks) = page.column_chunks.get_mut(1) {
            chunks.string_values = vec![value.to_owned(), value.to_owned()];
        }
        page
    }

    fn double_click_column_divider(
        runtime: &mut rune::Runtime<CellActivationState>,
        column_id: &str,
    ) {
        runtime.frame(0.0);
        let divider = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "separator"
                    && element.key.as_deref() == Some("resize")
                    && element.path.contains(column_id)
            })
            .expect("column resize divider is mounted");
        let (x, y) = (
            divider.rect[0] + divider.rect[2] / 2.0,
            divider.rect[1] + divider.rect[3] / 2.0,
        );
        for _ in 0..2 {
            runtime.pointer_down(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 120.0);
        }
        runtime.frame(1.0 / 120.0);
        runtime.frame(1.0 / 120.0);
    }

    #[test]
    fn divider_double_click_autofits_column_to_long_content() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state.grid.install_page(
            prepare_page("db/table", &long_value_page(&"x".repeat(40)), None).unwrap(),
        );
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        double_click_column_divider(&mut runtime, &column_id);
        let width = runtime.state.grid.table.column_width(&column_id);
        assert!(
            width.is_some_and(|w| w > 220.0 && w <= 1200.0),
            "long content should widen the column: {width:?}"
        );
    }

    #[test]
    fn divider_double_click_autofit_respects_1200_point_cap() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state.grid.install_page(
            prepare_page("db/table", &long_value_page(&"W".repeat(400)), None).unwrap(),
        );
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        double_click_column_divider(&mut runtime, &column_id);
        assert_eq!(
            runtime.state.grid.table.column_width(&column_id),
            Some(1200.0)
        );
    }

    #[test]
    fn divider_double_click_autofit_persists_across_frames() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state.grid.install_page(
            prepare_page("db/table", &long_value_page(&"x".repeat(40)), None).unwrap(),
        );
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        double_click_column_divider(&mut runtime, &column_id);
        let width = runtime.state.grid.table.column_width(&column_id);
        for _ in 0..3 {
            runtime.frame(1.0 / 120.0);
            assert_eq!(runtime.state.grid.table.column_width(&column_id), width);
        }
        assert!(width.is_some_and(|w| w > 220.0 && w <= 1200.0));
    }

    fn refresh_visual_state() -> CellActivationState {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let changed = crate::snapshot_diff::DiffCell { row: 0, column: 1 };
        state.grid.install_diff(Some(Arc::new(SnapshotDiff {
            added_rows: vec![1],
            changed_cells: vec![changed],
            changed_cell_set: [changed].into_iter().collect(),
        })));
        state
    }

    #[test]
    fn refresh_visuals_follow_source_rows_after_sort_and_find() {
        let mut state = refresh_visual_state();
        state.grid.set_local_sort_enabled(true);
        assert!(state.grid.apply_local_sort("id", SortDir::Descending));
        state.grid.set_find_query("row".into());
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        runtime.frame(1.0);
        let color = |label: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|e| e.text.as_deref() == Some(label))
                .unwrap()
                .text_color
                .unwrap()
        };
        let (_, expected) = refresh_highlight_colors(false);
        assert_eq!(color("first row"), expected);
        assert_ne!(color("second row"), expected);
        runtime.update(|state, _| state.grid.reset_diff());
        runtime.frame(1.0);
        assert_ne!(color_after_refresh(&runtime, "first row"), expected);
    }

    fn color_after_refresh(
        runtime: &rune::Runtime<CellActivationState>,
        label: &str,
    ) -> rune::Color {
        runtime
            .elements()
            .into_iter()
            .find(|e| e.text.as_deref() == Some(label))
            .unwrap()
            .text_color
            .unwrap()
    }

    #[test]
    fn refresh_visuals_render_at_shell_sizes() {
        use rune::tooling::{headless, Args};
        let output =
            std::env::temp_dir().join(format!("mydbms-grid-refresh-{}", std::process::id()));
        std::fs::create_dir_all(&output).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let png = output.join(format!("{width}x{height}.png"));
            let args = Args::parse_from(
                [
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--size".into(),
                    format!("{width}x{height}"),
                    "--scale".into(),
                    "1".into(),
                    "--theme".into(),
                    "dark".into(),
                ]
                .into(),
            );
            let spec = rune::AppSpec::new(
                "Refresh diff",
                (width as f32, height as f32),
                refresh_visual_state,
                activation_view,
            );
            headless(rune::App::new(spec).windowless(), args);
            let image = std::fs::read(&png).unwrap();
            assert_eq!(&image[..8], b"\x89PNG\r\n\x1a\n");
        }
        eprintln!("refresh render artifacts: {}", output.display());
    }

    #[test]
    fn full_shell_refresh_visuals_export_at_both_sizes() {
        use rune::tooling::{headless, Args};
        fn fixture() -> crate::State {
            let mut state = crate::State::default();
            crate::fixture_grid_scene(&mut state);
            let changed = crate::snapshot_diff::DiffCell { row: 0, column: 1 };
            state.grid.install_diff(Some(Arc::new(SnapshotDiff {
                added_rows: vec![1],
                changed_cells: vec![changed],
                changed_cell_set: [changed].into_iter().collect(),
            })));
            state
        }
        let output =
            std::env::temp_dir().join(format!("mydbms-shell-refresh-{}", std::process::id()));
        std::fs::create_dir_all(&output).unwrap();
        for (width, height, dark) in [(900u32, 620u32, false), (900, 620, true), (1280, 800, true)]
        {
            let theme = if dark { "dark" } else { "light" };
            let mut runtime = rune::Runtime::new(
                fixture(),
                crate::view,
                (width as f32, height as f32),
                rune::Env::new(dark, 1.0),
            );
            runtime.frame(0.0);
            runtime.frame(1.0);
            let (cell_fill, green) = refresh_highlight_colors(dark);
            let elements = runtime.elements();
            let changed = elements
                .iter()
                .find(|e| e.text.as_deref() == Some("invoice.created"))
                .expect("changed cell rendered");
            assert_eq!(changed.text_color, Some(green));
            assert!(
                elements.iter().any(|e| e.fill == cell_fill),
                "stronger changed-cell fill rendered"
            );
            let path = output.join(format!("{theme}-{width}x{height}.png"));
            let spec = rune::AppSpec::new(
                "Full shell refresh",
                (width as f32, height as f32),
                fixture,
                crate::view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--scale".into(),
                "1".into(),
                "--theme".into(),
                theme.into(),
                "--at".into(),
                "0.25".into(),
            ]);
            headless(rune::App::new(spec).windowless(), args);
            let png = std::fs::read(path).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
        eprintln!("full-shell refresh render artifacts: {}", output.display());
    }

    #[test]
    fn mounted_refresh_uses_distinct_cell_and_find_fills() {
        for dark in [false, true] {
            let mut state = refresh_visual_state();
            // Keep both fixture rows visible while testing the find layer.
            state.grid.set_find_query("row".into());
            let mut runtime = rune::Runtime::new(
                state,
                activation_view,
                (900.0, 620.0),
                rune::Env::new(dark, 1.0),
            );
            runtime.frame(0.0);
            runtime.frame(1.0);
            let elements = runtime.elements();
            let (diff_fill, diff_text) = refresh_highlight_colors(dark);
            assert_eq!(elements.iter().filter(|e| e.fill == diff_fill).count(), 1);
            // Find is now a run highlight on the matched substring: the mark
            // carries the run text, and the old full-cell wash is gone.
            assert!(
                elements
                    .iter()
                    .any(|e| e.role == "mark" && e.text.as_deref() == Some("row")),
                "the matched substring is highlighted"
            );
            assert!(!elements
                .iter()
                .any(|e| e.key.as_deref() == Some("find-wash")));
            let (a, b) = (diff_fill.luminance(), diff_text.luminance());
            assert!((a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5);
        }
    }

    #[test]
    fn legacy_grid_plain_header_click_still_sorts() {
        fn legacy_view(state: &CellActivationState, cx: &mut rune::Cx<CellActivationState>) -> El {
            let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
            build_with_cell_actions(
                state,
                &kit,
                |state, name, direction, _| {
                    state.header_sorts.push((
                        name.to_owned(),
                        HeaderSortScope::Database,
                        direction,
                    ));
                },
                None,
                None,
                None,
            )
        }
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            legacy_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let header = runtime
            .elements()
            .into_iter()
            .find(|e| e.role == "columnheader" && e.key.as_deref() == Some(&id))
            .unwrap();
        let (x, y) = (header.rect[0] + 30.0, header.rect[1] + header.rect[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert_eq!(
            runtime.state.header_sorts,
            vec![(
                "note".to_owned(),
                HeaderSortScope::Database,
                SortDir::Ascending
            )]
        );
        assert!(runtime.state.grid.header_menu.is_none());
    }

    #[test]
    fn mounted_header_menu_selects_and_clears_column_scope_for_selected_row_copy() {
        let mut state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = rune::Runtime::new(
            state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let header = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "columnheader" && element.key.as_deref() == Some(&column_id)
            })
            .unwrap();
        let (hx, hy) = (header.rect[0] + 40.0, header.rect[1] + header.rect[3] / 2.0);
        runtime.secondary_down(hx, hy);
        runtime.secondary_up(hx, hy);
        runtime.frame(1.0 / 120.0);
        let select = runtime
            .elements()
            .into_iter()
            .find(|element| {
                (element.role == "menuitem" || element.role == "menuitemcheckbox")
                    && element.label.as_deref() == Some("Select Column")
            })
            .expect("Select Column action");
        let (x, y) = (select.rect[0] + 30.0, select.rect[1] + select.rect[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert_eq!(runtime.state.grid.selected_column(), Some(1));
        assert_eq!(runtime.state.grid.export_column_scope(), Some(vec![1]));
        let row = runtime.state.grid.row_identity_at(0).unwrap().to_owned();
        runtime.state.grid.table_state_mut().select(row);
        assert!(runtime
            .state
            .grid
            .selected_rows_csv()
            .unwrap()
            .starts_with("note\r\n"));

        let mut clear_state = CellActivationState {
            grid: GridState::default(),
            opened: Vec::new(),
            header_sorts: Vec::new(),
        };
        clear_state
            .grid
            .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
        clear_state.grid.select_column(1);
        let mut clear_runtime = rune::Runtime::new(
            clear_state,
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        clear_runtime.frame(0.0);
        let header = clear_runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "columnheader" && element.key.as_deref() == Some(&column_id)
            })
            .unwrap();
        let (hx, hy) = (header.rect[0] + 40.0, header.rect[1] + header.rect[3] / 2.0);
        clear_runtime.secondary_down(hx, hy);
        clear_runtime.secondary_up(hx, hy);
        clear_runtime.frame(1.0 / 120.0);
        let clear = clear_runtime
            .elements()
            .into_iter()
            .find(|element| {
                (element.role == "menuitem" || element.role == "menuitemcheckbox")
                    && element.label.as_deref() == Some("Clear Column Selection")
            })
            .expect("Clear Column Selection action");
        let (x, y) = (clear.rect[0] + 30.0, clear.rect[1] + clear.rect[3] / 2.0);
        clear_runtime.pointer_down(x, y);
        clear_runtime.frame(1.0 / 120.0);
        clear_runtime.pointer_up(x, y);
        clear_runtime.frame(1.0 / 120.0);
        assert_eq!(clear_runtime.state.grid.selected_column(), None);
    }

    #[test]
    fn mounted_header_menu_dispatches_each_sort_scope_and_direction() {
        for (label, scope, direction) in [
            (
                "Sort Database Ascending",
                HeaderSortScope::Database,
                SortDir::Ascending,
            ),
            (
                "Sort Database Descending",
                HeaderSortScope::Database,
                SortDir::Descending,
            ),
            (
                "Sort Current Page Ascending",
                HeaderSortScope::CurrentPage,
                SortDir::Ascending,
            ),
            (
                "Sort Current Page Descending",
                HeaderSortScope::CurrentPage,
                SortDir::Descending,
            ),
            ("Clear Sort", HeaderSortScope::Clear, SortDir::Ascending),
        ] {
            let mut state = CellActivationState {
                grid: GridState::default(),
                opened: Vec::new(),
                header_sorts: Vec::new(),
            };
            state
                .grid
                .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
            if scope == HeaderSortScope::Clear {
                state.grid.database_sort = Some(("note".into(), SortDir::Ascending));
            }
            let column_id = state.grid.column_identity_at(1).unwrap().to_owned();
            state
                .grid
                .table
                .set_column_width(state.grid.column_identity_at(0).unwrap().to_owned(), 245.0);
            state.grid.table.set_column_width(column_id.clone(), 287.0);
            let mut runtime = rune::Runtime::new(
                state,
                activation_view,
                (900.0, 620.0),
                rune::Env::new(false, 1.0),
            );
            runtime.frame(0.0);
            let header = runtime
                .elements()
                .into_iter()
                .find(|element| {
                    element.role == "columnheader" && element.key.as_deref() == Some(&column_id)
                })
                .unwrap();
            let (hx, hy) = (header.rect[0] + 40.0, header.rect[1] + header.rect[3] / 2.0);
            runtime.secondary_down(hx, hy);
            runtime.secondary_up(hx, hy);
            runtime.frame(1.0 / 120.0);
            let sort = runtime
                .elements()
                .into_iter()
                .find(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some(label)
                })
                .expect("sort action");
            let (x, y) = (sort.rect[0] + 30.0, sort.rect[1] + sort.rect[3] / 2.0);
            runtime.pointer_down(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 120.0);
            assert_eq!(
                runtime.state.header_sorts,
                vec![("note".to_owned(), scope, direction)]
            );
        }
    }

    #[test]
    fn clear_sort_is_inert_until_that_column_is_actively_sorted() {
        fn choose_clear(runtime: &mut rune::Runtime<CellActivationState>) {
            let item = runtime
                .elements()
                .into_iter()
                .find(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some("Clear Sort")
                })
                .expect("Clear Sort is mounted");
            let (x, y) = (item.rect[0] + 30.0, item.rect[1] + item.rect[3] / 2.0);
            runtime.pointer_down(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 120.0);
        }
        fn scene(sorted: bool) -> CellActivationState {
            let mut state = CellActivationState {
                grid: GridState::default(),
                opened: Vec::new(),
                header_sorts: Vec::new(),
            };
            state
                .grid
                .install_page(prepare_page("profile/db/table", &activation_page(), None).unwrap());
            if sorted {
                state.grid.database_sort = Some(("note".into(), SortDir::Ascending));
            }
            state.grid.header_menu = Some((1, (180.0, 70.0)));
            state
        }

        let mut runtime = rune::Runtime::new(
            scene(false),
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        choose_clear(&mut runtime);
        assert!(
            runtime.state.header_sorts.is_empty(),
            "Clear Sort is disabled without an active sort"
        );

        let mut runtime = rune::Runtime::new(
            scene(true),
            activation_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        choose_clear(&mut runtime);
        assert_eq!(
            runtime.state.header_sorts,
            vec![(
                "note".to_owned(),
                HeaderSortScope::Clear,
                SortDir::Ascending
            )]
        );
    }

    #[test]
    fn mounted_timestamp_header_submenu_preserves_existing_items_and_dispatches_scoped_modes() {
        let mut page = activation_page();
        page.columns.as_mut().unwrap()[1].data_type = "DATETIME".into();
        let mut state = TimestampHeaderState::default();
        state
            .grid
            .install_page(prepare_page("profile-a/tenant-a/events", &page, None).unwrap());
        state.grid.header_menu = Some((1, (180.0, 70.0)));
        let mut runtime = rune::Runtime::new(
            state,
            timestamp_header_view,
            (900.0, 620.0),
            rune::Env::new(false, 1.0),
        );
        runtime.frame(0.0);

        for label in [
            "Timestamp display (UTC)",
            "Raw",
            "Local",
            "UTC",
            "Relative",
            "Use global default",
            "Sort Database Ascending",
            "Select Column",
            "Clear Column Selection",
            "Copy Column Name",
        ] {
            let elements = runtime.elements();
            assert!(
                elements.iter().any(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some(label)
                }),
                "timestamp header menu item {label:?} is mounted; labels={:?}",
                elements
                    .iter()
                    .filter_map(|element| element.label.clone())
                    .collect::<Vec<_>>()
            );
        }

        let choose = |runtime: &mut rune::Runtime<TimestampHeaderState>, label: &str| {
            let item = runtime
                .elements()
                .into_iter()
                .find(|element| {
                    (element.role == "menuitem" || element.role == "menuitemcheckbox")
                        && element.label.as_deref() == Some(label)
                })
                .unwrap_or_else(|| panic!("header menu action {label:?} is mounted"));
            let point = (item.rect[0] + 30.0, item.rect[1] + item.rect[3] / 2.0);
            runtime.pointer_down(point.0, point.1);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(point.0, point.1);
            runtime.frame(1.0 / 120.0);
        };
        choose(&mut runtime, "Raw");
        runtime.update(|state, _| state.grid.header_menu = Some((1, (180.0, 70.0))));
        runtime.frame(1.0 / 120.0);
        choose(&mut runtime, "Use global default");
        assert_eq!(
            runtime.state.actions,
            vec![
                (
                    "note".into(),
                    HeaderTimestampContext {
                        profile_id: "profile-a".into(),
                        database: "tenant-a".into(),
                        table: "events".into(),
                        tab_id: "tab-a".into(),
                        page_generation: 5,
                        schema_generation: 7,
                    },
                    HeaderTimestampAction::Raw,
                ),
                (
                    "note".into(),
                    HeaderTimestampContext {
                        profile_id: "profile-a".into(),
                        database: "tenant-a".into(),
                        table: "events".into(),
                        tab_id: "tab-a".into(),
                        page_generation: 5,
                        schema_generation: 7,
                    },
                    HeaderTimestampAction::UseGlobalDefault,
                ),
            ]
        );
        assert!(runtime.state.grid.header_menu.is_none());
    }

    #[test]
    fn browse_and_sql_grid_column_selections_are_isolated() {
        let page = activation_page();
        let mut browse_grid = GridState::default();
        let mut sql_grid = GridState::default();
        browse_grid.install_page(prepare_page("profile/db/browse", &page, None).unwrap());
        sql_grid.install_page(prepare_page("profile/db/query-results", &page, None).unwrap());
        browse_grid.select_column(1);
        assert_eq!(browse_grid.export_column_scope(), Some(vec![1]));
        assert_eq!(sql_grid.export_column_scope(), None);
        sql_grid.select_column(0);
        assert_eq!(browse_grid.export_column_scope(), Some(vec![1]));
        assert_eq!(sql_grid.export_column_scope(), Some(vec![0]));
    }

    #[test]
    fn zero_row_page_with_declared_columns_and_no_chunks_decodes_from_cache() {
        // The exact shape that produced "The table page could not be decoded":
        // a filter matching zero rows returns row_count=0, column_count=N, and
        // NO column chunks (chunks are slices of rows). Assert both the omitted
        // metadata and empty-metadata shapes.
        let cached = vec![
            TableColumnRecord {
                name: "entity_id".into(),
                data_type: "VARCHAR(36)".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "filter_id".into(),
                data_type: "BIGINT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "time_created".into(),
                data_type: "DATETIME(6)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "tenant_id".into(),
                data_type: "BIGINT".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        for columns in [None, Some(Vec::new())] {
            let page = TablePageRecord {
                columns,
                column_chunks: Vec::new(),
                offset: 0,
                page_size: 25,
                has_more: false,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: false,
                row_count: 0,
                column_count: 4,
                schema_generation: 1,
                effective_sort: None,
            };
            let prepared = super::prepare_page_with_timestamps(
                "profile:db:table",
                &page,
                Some(&cached),
                crate::settings::TimestampDisplayMode::Raw,
                0,
            )
            .expect("zero-row page with cached schema must decode");
            let mut grid = GridState::default();
            grid.install_page(prepared);
            assert_eq!(grid.row_count(), 0);
            assert_eq!(grid.column_metadata().len(), 4);
        }
    }

    #[test]
    fn non_empty_page_with_wrong_chunk_count_is_still_rejected() {
        let page = TablePageRecord {
            columns: None,
            column_chunks: Vec::new(),
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 4,
            schema_generation: 1,
            effective_sort: None,
        };
        assert!(super::prepare_page_with_timestamps(
            "profile:db:table",
            &page,
            None,
            crate::settings::TimestampDisplayMode::Raw,
            0,
        )
        .is_err());
    }
}
