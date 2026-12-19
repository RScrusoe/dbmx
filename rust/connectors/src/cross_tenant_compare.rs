//! Bounded, read-only comparison of two databases on one connection profile.
//!
//! Nothing here starts by itself: callers invoke an explicit user action, and
//! there is no background scan, durable cache, or generated sync SQL. Reads are
//! either one fixed metadata statement per database or bounded `SELECT` pages
//! of the same table. Every finding, row, and text field is hard bounded.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
};

use my_dbms_domain::QueryRequest;

use crate::{
    complete_diagnostic, diagnostics::DiagnosticDetails, map_sqlx_error, query_is_read_only,
    quote_identifier, validate_identifier, ColumnDescription, ConnectorError, DatabaseExplorer,
    MySqlExplorer, TableCellValue,
};

/// One metadata query is capped so a large tenant cannot flood memory.
pub const MAX_COMPARE_METADATA_ROWS: usize = 10_000;
/// Tables are reported at most this many times per side.
pub const MAX_COMPARE_TABLES: usize = 500;
/// Columns included in one column-difference detail.
pub const MAX_COMPARE_COLUMNS_PER_TABLE: usize = 64;
/// Hard cap on findings returned by one structure comparison.
pub const MAX_COMPARE_FINDINGS: usize = 100;
/// Hard cap on rows buffered per side by one row comparison.
pub const MAX_COMPARE_ROWS_PER_SIDE: usize = 400;
/// At most this many bounded pages are read per side.
pub const MAX_COMPARE_PAGES: usize = 4;
/// Bounded preview rows returned to the UI.
pub const MAX_COMPARE_SAMPLES: usize = 8;
/// Hard cap on every text field produced here.
pub const MAX_COMPARE_TEXT_CHARS: usize = 120;
const MAX_COMPARE_FINGERPRINT_CHARS: usize = 512;
/// Largest page size accepted from the UI.
pub const MAX_COMPARE_PAGE_SIZE: u32 = 200;
pub const DEFAULT_COMPARE_PAGE_SIZE: u32 = 100;

/// The only structure statement this entry point can execute. It is checked
/// against the same read-only shape gate as an ordinary read-only profile, and
/// the database name is bound rather than interpolated.
pub const COMPARE_STRUCTURE_SQL: &str = "SELECT CAST(t.table_name AS CHAR), \
         CAST(c.column_name AS CHAR), CAST(c.column_type AS CHAR), \
         CAST(c.is_nullable AS CHAR), CAST(c.column_key AS CHAR), \
         CAST(c.ordinal_position AS CHAR) \
         FROM information_schema.tables t \
         INNER JOIN information_schema.columns c \
                 ON c.table_schema = t.table_schema AND c.table_name = t.table_name \
         WHERE t.table_schema = ? AND t.table_type = 'BASE TABLE' \
         ORDER BY t.table_name, c.ordinal_position \
         LIMIT 10000";

/// Kind of one bounded structure finding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StructureDifferenceKind {
    /// The table exists only in the left (first) database.
    TableOnlyInLeft,
    /// The table exists only in the right (second) database.
    TableOnlyInRight,
    /// The table exists in both but its columns differ.
    ColumnsDiffer,
}

/// One read-only structure finding. Never contains a statement to apply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructureDifference {
    pub kind: StructureDifferenceKind,
    pub table: String,
    /// Bounded plain-language description of the difference.
    pub detail: String,
}

/// Bounded result of one explicit structure comparison.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StructureComparison {
    pub tables_left: u32,
    pub tables_right: u32,
    pub tables_common: u32,
    pub differences: Vec<StructureDifference>,
    pub rows_examined: u32,
    /// True when a hard cap dropped rows, tables, columns, or findings.
    pub truncated: bool,
    pub cancelled: bool,
}

/// One decoded metadata row. Fields stay optional and unparsed so partially
/// populated server metadata can be skipped safely.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ComparedColumnRow {
    pub table: Option<String>,
    pub column: Option<String>,
    pub column_type: Option<String>,
    pub nullable: Option<String>,
    pub column_key: Option<String>,
    pub ordinal: Option<String>,
}

/// Kind of one bounded row finding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowDifferenceKind {
    /// Row present only in the right (second) database.
    Added,
    /// Row present only in the left (first) database.
    Missing,
    /// Row present in both with different column values.
    Changed,
}

/// One bounded sample row attached to a finding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComparedRowSample {
    pub kind: RowDifferenceKind,
    pub key: String,
    /// Bounded preview of the row's values. Copyable text, never SQL.
    pub detail: String,
}

/// Counts and bounded samples produced by pure row analysis.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RowDifferenceCounts {
    pub added: u32,
    pub missing: u32,
    pub changed: u32,
    pub samples: Vec<ComparedRowSample>,
    pub truncated: bool,
}

/// One row reduced to a stable key, a value fingerprint, and a bounded preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComparedRow {
    pub key: String,
    pub fingerprint: String,
    pub preview: String,
}

/// Bounded result of one explicit row comparison for one table.
///
/// The flags are kept separate because callers display and act on them
/// independently; replacing them with an enum would change a public Rust-only
/// type used by the app without adding any behavior.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RowComparison {
    pub table: String,
    pub left_rows: u32,
    pub right_rows: u32,
    pub added: u32,
    pub missing: u32,
    pub changed: u32,
    pub samples: Vec<ComparedRowSample>,
    /// True when a primary key was missing or differed between the two sides,
    /// so whole-row identity was used instead.
    pub key_fallback_used: bool,
    /// True when no deterministic shared primary key exists: only bounded
    /// `COUNT(*)` results are reported and no row-level diff is computed.
    pub counts_only: bool,
    pub truncated: bool,
    pub cancelled: bool,
}

/// Combined result of one explicit comparison.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DatabaseComparison {
    pub structure: StructureComparison,
    pub rows: Option<RowComparison>,
}

/// Bounded collection produced by [`collect_bounded_pages`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundedPageCollection<T> {
    pub items: Vec<T>,
    pub cancelled: bool,
    pub truncated: bool,
}

impl<T> Default for BoundedPageCollection<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            cancelled: false,
            truncated: false,
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ColumnSignature {
    ordinal: u32,
    column_type: String,
    nullable: String,
    column_key: String,
}

impl MySqlExplorer {
    /// Compares table and column structure between two databases on this same
    /// profile. Each side is read with one fixed, bounded metadata statement.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid identifier, a failed
    /// read-only gate, or a failed or timed-out metadata query.
    pub async fn compare_structure(
        &self,
        left_database: &str,
        right_database: &str,
    ) -> Result<StructureComparison, ConnectorError> {
        let left = self.fetch_compare_structure_rows(left_database).await?;
        let right = self.fetch_compare_structure_rows(right_database).await?;
        Ok(analyze_structure(&left, &right))
    }

    /// Compares bounded rows of the same table between two databases on this
    /// same profile. `cancelled` is checked between pages, never per cell.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid identifier or a failed
    /// or timed-out metadata or page query.
    pub async fn compare_table_rows(
        &self,
        left_database: &str,
        right_database: &str,
        table: &str,
        page_size: u32,
        cancelled: &AtomicBool,
    ) -> Result<RowComparison, ConnectorError> {
        validate_identifier(left_database, "database")?;
        validate_identifier(right_database, "database")?;
        validate_identifier(table, "table")?;
        let page_size = clamp_compare_page_size(page_size);

        let left_pk = self.primary_key_for_compare(left_database, table).await?;
        let right_pk = self.primary_key_for_compare(right_database, table).await?;
        let key_fallback_used = compare_uses_key_fallback(&left_pk, &right_pk);
        if key_fallback_used {
            // An unordered LIMIT/OFFSET page would give different rows on the
            // two sides, so any added/missing/changed count would be bogus.
            return self
                .compare_counts_only(left_database, right_database, table, cancelled)
                .await;
        }
        let order_key: &[String] = &left_pk;

        let left_rows = self
            .read_compare_rows(left_database, table, order_key, page_size, cancelled)
            .await?;
        let right_rows = self
            .read_compare_rows(right_database, table, order_key, page_size, cancelled)
            .await?;

        let mut result = RowComparison {
            table: bounded_text(table, MAX_COMPARE_TEXT_CHARS),
            left_rows: bounded_count(left_rows.len()),
            right_rows: bounded_count(right_rows.len()),
            key_fallback_used,
            cancelled: cancelled.load(Ordering::Relaxed),
            ..RowComparison::default()
        };
        let counts = analyze_rows(&left_rows, &right_rows);
        result.added = counts.added;
        result.missing = counts.missing;
        result.changed = counts.changed;
        result.samples = counts.samples;
        result.truncated = counts.truncated;
        Ok(result)
    }

    async fn fetch_compare_structure_rows(
        &self,
        database: &str,
    ) -> Result<Vec<ComparedColumnRow>, ConnectorError> {
        validate_identifier(database, "database")?;
        if !query_is_read_only(COMPARE_STRUCTURE_SQL) {
            return Err(ConnectorError::InvalidQuery);
        }
        let mut span = self.diagnostics.begin_statement(
            "compare structure metadata",
            Some(database),
            None,
            COMPARE_STRUCTURE_SQL,
            1,
        );
        if let Some(active) = span.as_mut() {
            self.diagnostics.set_parameters(active, [database]);
        }
        let query = async {
            tokio::time::timeout(
                self.query_timeout,
                sqlx::query_as::<_, (String, String, String, String, String, String)>(
                    COMPARE_STRUCTURE_SQL,
                )
                .bind(database)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "compare structure metadata",
            })
            .and_then(|rows| {
                rows.map_err(|error| map_sqlx_error(&error, "compare structure metadata"))
            })
        };
        let rows = complete_diagnostic(&self.diagnostics, span, query.await, |rows| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(6),
                ..DiagnosticDetails::default()
            }
        })?;
        Ok(rows
            .into_iter()
            .map(
                |(table, column, column_type, nullable, column_key, ordinal)| ComparedColumnRow {
                    table: Some(table),
                    column: Some(column),
                    column_type: Some(column_type),
                    nullable: Some(nullable),
                    column_key: Some(column_key),
                    ordinal: Some(ordinal),
                },
            )
            .collect())
    }

    async fn primary_key_for_compare(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<String>, ConnectorError> {
        match self.describe_primary_key(database, table).await {
            Ok(columns) => Ok(columns),
            Err(ConnectorError::TableHasNoPrimaryKey | ConnectorError::InvalidCellUpdate) => {
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    async fn read_compare_rows(
        &self,
        database: &str,
        table: &str,
        order_key: &[String],
        page_size: u32,
        cancelled: &AtomicBool,
    ) -> Result<Vec<ComparedRow>, ConnectorError> {
        collect_bounded_pages(
            MAX_COMPARE_PAGES,
            MAX_COMPARE_ROWS_PER_SIDE,
            cancelled,
            |page| async move {
                let sql = compare_page_sql(
                    table,
                    order_key,
                    page_size,
                    page as u64 * u64::from(page_size),
                )?;
                let request = QueryRequest {
                    sql,
                    row_limit: page_size,
                };
                let result = DatabaseExplorer::execute_query(self, database, &request).await?;
                let columns = result.columns.clone();
                let rows = result
                    .rows
                    .iter()
                    .filter_map(|row| compared_row(row, &columns, order_key))
                    .collect::<Vec<_>>();
                Ok((rows, result.has_more))
            },
        )
        .await
        .map(|collected| collected.items)
    }

    /// Counts both sides without buffering rows when no deterministic shared
    /// primary key exists. Cancellation is checked between the two reads and
    /// every number stays bounded.
    async fn compare_counts_only(
        &self,
        left_database: &str,
        right_database: &str,
        table: &str,
        cancelled: &AtomicBool,
    ) -> Result<RowComparison, ConnectorError> {
        let mut result = RowComparison {
            table: bounded_text(table, MAX_COMPARE_TEXT_CHARS),
            key_fallback_used: true,
            counts_only: true,
            truncated: true,
            cancelled: cancelled.load(Ordering::Relaxed),
            ..RowComparison::default()
        };
        if result.cancelled {
            return Ok(result);
        }
        result.left_rows = self
            .read_compare_count(left_database, table, cancelled)
            .await?;
        result.cancelled = cancelled.load(Ordering::Relaxed);
        if result.cancelled {
            return Ok(result);
        }
        result.right_rows = self
            .read_compare_count(right_database, table, cancelled)
            .await?;
        result.cancelled = cancelled.load(Ordering::Relaxed);
        Ok(result)
    }

    async fn read_compare_count(
        &self,
        database: &str,
        table: &str,
        cancelled: &AtomicBool,
    ) -> Result<u32, ConnectorError> {
        let request = QueryRequest {
            sql: compare_count_sql(table)?,
            row_limit: 1,
        };
        let page = DatabaseExplorer::execute_query(self, database, &request).await?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(0);
        }
        Ok(page
            .rows
            .first()
            .and_then(|row| row.first())
            .map_or(0, count_from_cell))
    }
}

/// Returns the bounded, read-only `SELECT COUNT(*)` used when no shared key
/// can order the two sides. It returns one row and never buffers table data.
///
/// # Errors
///
/// Returns an invalid-identifier error when the table name is empty.
pub fn compare_count_sql(table: &str) -> Result<String, ConnectorError> {
    validate_identifier(table, "table")?;
    Ok(format!("SELECT COUNT(*) FROM {}", quote_identifier(table)))
}

fn count_from_cell(cell: &TableCellValue) -> u32 {
    match cell {
        TableCellValue::SignedInteger(value) => u32::try_from(*value).unwrap_or(0),
        TableCellValue::UnsignedInteger(value) => {
            bounded_count(usize::try_from(*value).unwrap_or(usize::MAX))
        }
        TableCellValue::Text { value, .. } => value.parse::<u64>().map_or(0, |value| {
            bounded_count(usize::try_from(value).unwrap_or(usize::MAX))
        }),
        _ => 0,
    }
}

/// Returns the bounded, read-only `SELECT` used for one comparison page.
///
/// Only validated identifiers and integers reach this builder; the caller must
/// have validated `table` and every key column. No write statement is produced.
///
/// # Errors
///
/// Returns an invalid-identifier error when the table name is empty.
pub fn compare_page_sql(
    table: &str,
    order_key: &[String],
    page_size: u32,
    offset: u64,
) -> Result<String, ConnectorError> {
    validate_identifier(table, "table")?;
    let mut sql = format!("SELECT * FROM {}", quote_identifier(table));
    if !order_key.is_empty() {
        let order = order_key
            .iter()
            .map(|column| quote_identifier(column))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(" ORDER BY ");
        sql.push_str(&order);
    }
    let _ = write!(
        sql,
        " LIMIT {} OFFSET {}",
        clamp_compare_page_size(page_size),
        offset
    );
    Ok(sql)
}

/// Maps a UI page size onto the connector's accepted page sizes.
#[must_use]
pub fn clamp_compare_page_size(requested: u32) -> u32 {
    match requested.clamp(25, MAX_COMPARE_PAGE_SIZE) {
        200.. => 200,
        100.. => 100,
        50.. => 50,
        _ => 25,
    }
}

/// Reads at most `max_pages` pages, checking `cancelled` before each one.
///
/// The fetch closure returns each page's items plus whether more rows exist.
/// Items beyond `max_items`, extra pages, and findings are reported through
/// `truncated` rather than buffered.
///
/// # Errors
///
/// Propagates the first fetch error.
pub async fn collect_bounded_pages<T, F, Fut>(
    max_pages: usize,
    max_items: usize,
    cancelled: &AtomicBool,
    mut fetch: F,
) -> Result<BoundedPageCollection<T>, ConnectorError>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, bool), ConnectorError>>,
{
    let mut collected = BoundedPageCollection::default();
    for page in 0..max_pages {
        if cancelled.load(Ordering::Relaxed) {
            collected.cancelled = true;
            break;
        }
        let (items, has_more) = fetch(page).await?;
        let remaining = max_items.saturating_sub(collected.items.len());
        if items.len() > remaining {
            collected.truncated = true;
        }
        collected.items.extend(items.into_iter().take(remaining));
        if !has_more || collected.items.len() >= max_items {
            break;
        }
    }
    Ok(collected)
}

/// Analyzes two bounded metadata catalogs without touching a database.
#[must_use]
pub fn analyze_structure(
    left: &[ComparedColumnRow],
    right: &[ComparedColumnRow],
) -> StructureComparison {
    let mut result = StructureComparison {
        rows_examined: bounded_count(left.len().saturating_add(right.len())),
        truncated: left.len() > MAX_COMPARE_METADATA_ROWS
            || right.len() > MAX_COMPARE_METADATA_ROWS,
        ..StructureComparison::default()
    };
    let left_tables = group_columns(left);
    let right_tables = group_columns(right);
    result.tables_left = bounded_count(left_tables.len());
    result.tables_right = bounded_count(right_tables.len());
    result.tables_common = bounded_count(
        left_tables
            .keys()
            .filter(|table| right_tables.contains_key(*table))
            .count(),
    );

    for (table, columns) in &left_tables {
        match right_tables.get(table) {
            None => push_structure(
                &mut result,
                StructureDifferenceKind::TableOnlyInLeft,
                table,
                "Present in the left database only.",
            ),
            Some(right_columns) => {
                let detail = column_difference_detail(columns, right_columns);
                if !detail.is_empty() {
                    push_structure(
                        &mut result,
                        StructureDifferenceKind::ColumnsDiffer,
                        table,
                        &detail,
                    );
                }
            }
        }
    }
    for table in right_tables.keys() {
        if !left_tables.contains_key(table) {
            push_structure(
                &mut result,
                StructureDifferenceKind::TableOnlyInRight,
                table,
                "Present in the right database only.",
            );
        }
    }
    result
}

fn push_structure(
    result: &mut StructureComparison,
    kind: StructureDifferenceKind,
    table: &str,
    detail: &str,
) {
    if result.differences.len() >= MAX_COMPARE_FINDINGS {
        result.truncated = true;
        return;
    }
    result.differences.push(StructureDifference {
        kind,
        table: bounded_text(table, MAX_COMPARE_TEXT_CHARS),
        detail: bounded_text(detail, MAX_COMPARE_TEXT_CHARS),
    });
}

fn group_columns(
    rows: &[ComparedColumnRow],
) -> BTreeMap<String, BTreeMap<String, ColumnSignature>> {
    let mut tables: BTreeMap<String, BTreeMap<String, ColumnSignature>> = BTreeMap::new();
    for row in rows.iter().take(MAX_COMPARE_METADATA_ROWS) {
        let (Some(table), Some(column)) = (
            bounded_optional(row.table.as_deref(), MAX_COMPARE_TEXT_CHARS)
                .filter(|name| !name.trim().is_empty()),
            bounded_optional(row.column.as_deref(), MAX_COMPARE_TEXT_CHARS)
                .filter(|name| !name.trim().is_empty()),
        ) else {
            continue;
        };
        let ordinal = row
            .ordinal
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(u32::MAX);
        let signature = ColumnSignature {
            ordinal,
            column_type: bounded_optional(row.column_type.as_deref(), MAX_COMPARE_TEXT_CHARS)
                .unwrap_or_default(),
            nullable: bounded_optional(row.nullable.as_deref(), 8).unwrap_or_default(),
            column_key: bounded_optional(row.column_key.as_deref(), 16).unwrap_or_default(),
        };
        let columns = tables.entry(table).or_default();
        if columns.len() < MAX_COMPARE_COLUMNS_PER_TABLE || columns.contains_key(&column) {
            columns.insert(column, signature);
        }
    }
    tables
}

fn column_difference_detail(
    left: &BTreeMap<String, ColumnSignature>,
    right: &BTreeMap<String, ColumnSignature>,
) -> String {
    let mut left_only = Vec::new();
    let mut right_only = Vec::new();
    let mut changed = Vec::new();
    for (column, signature) in left {
        match right.get(column) {
            None => left_only.push(column.clone()),
            Some(other) if signature != other => changed.push(column.clone()),
            Some(_) => {}
        }
    }
    for column in right.keys() {
        if !left.contains_key(column) {
            right_only.push(column.clone());
        }
    }
    if left_only.is_empty() && right_only.is_empty() && changed.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    if !left_only.is_empty() {
        parts.push(format!("left only: {}", left_only.join(", ")));
    }
    if !right_only.is_empty() {
        parts.push(format!("right only: {}", right_only.join(", ")));
    }
    if !changed.is_empty() {
        parts.push(format!("different: {}", changed.join(", ")));
    }
    parts.join("; ")
}

/// Analyzes two bounded row sets without touching a database.
#[must_use]
pub fn analyze_rows(left: &[ComparedRow], right: &[ComparedRow]) -> RowDifferenceCounts {
    let left_rows: BTreeMap<&str, &ComparedRow> =
        left.iter().map(|row| (row.key.as_str(), row)).collect();
    let right_rows: BTreeMap<&str, &ComparedRow> =
        right.iter().map(|row| (row.key.as_str(), row)).collect();
    let mut counts = RowDifferenceCounts {
        truncated: left.len() > MAX_COMPARE_ROWS_PER_SIDE
            || right.len() > MAX_COMPARE_ROWS_PER_SIDE,
        ..RowDifferenceCounts::default()
    };
    for (key, left_row) in &left_rows {
        match right_rows.get(key) {
            None => push_sample(
                &mut counts,
                RowDifferenceKind::Missing,
                key,
                &left_row.preview,
            ),
            Some(right_row) if left_row.fingerprint != right_row.fingerprint => push_sample(
                &mut counts,
                RowDifferenceKind::Changed,
                key,
                &right_row.preview,
            ),
            Some(_) => {}
        }
    }
    for (key, right_row) in &right_rows {
        if !left_rows.contains_key(key) {
            push_sample(
                &mut counts,
                RowDifferenceKind::Added,
                key,
                &right_row.preview,
            );
        }
    }
    counts
}

fn push_sample(
    counts: &mut RowDifferenceCounts,
    kind: RowDifferenceKind,
    key: &str,
    preview: &str,
) {
    match kind {
        RowDifferenceKind::Added => counts.added = counts.added.saturating_add(1),
        RowDifferenceKind::Missing => counts.missing = counts.missing.saturating_add(1),
        RowDifferenceKind::Changed => counts.changed = counts.changed.saturating_add(1),
    }
    if counts.samples.len() >= MAX_COMPARE_SAMPLES {
        counts.truncated = true;
        return;
    }
    counts.samples.push(ComparedRowSample {
        kind,
        key: bounded_text(key, MAX_COMPARE_TEXT_CHARS),
        detail: bounded_text(preview, MAX_COMPARE_TEXT_CHARS),
    });
}

fn compared_row(
    row: &[TableCellValue],
    columns: &[ColumnDescription],
    primary_key: &[String],
) -> Option<ComparedRow> {
    if row.is_empty() || row.len() != columns.len() {
        return None;
    }
    let values = columns
        .iter()
        .zip(row)
        .map(|(column, value)| (column.name.clone(), cell_identity(value)))
        .collect::<Vec<_>>();
    let key_parts = if primary_key.is_empty() {
        values
            .iter()
            .map(|(_, value)| value.clone())
            .collect::<Vec<_>>()
    } else {
        primary_key
            .iter()
            .map(|name| {
                values
                    .iter()
                    .find(|(column, _)| column.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.clone())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    };
    if key_parts.iter().any(String::is_empty) {
        return None;
    }
    let mut fingerprint_parts = values
        .iter()
        .map(|(column, value)| format!("{column}={value}"))
        .collect::<Vec<_>>();
    fingerprint_parts.sort();
    Some(ComparedRow {
        key: bounded_text(&key_parts.join("|"), MAX_COMPARE_TEXT_CHARS),
        fingerprint: bounded_text(&fingerprint_parts.join(";"), MAX_COMPARE_FINGERPRINT_CHARS),
        preview: bounded_text(
            &values
                .iter()
                .take(3)
                .map(|(column, value)| format!("{column}: {value}"))
                .collect::<Vec<_>>()
                .join(", "),
            MAX_COMPARE_TEXT_CHARS,
        ),
    })
}

fn cell_identity(cell: &TableCellValue) -> String {
    let text = match cell {
        TableCellValue::Null => "<null>".to_owned(),
        TableCellValue::Boolean(value) => format!("b:{value}"),
        TableCellValue::SignedInteger(value) => format!("i:{value}"),
        TableCellValue::UnsignedInteger(value) => format!("u:{value}"),
        TableCellValue::FloatingPoint(value) => format!("f:{:016x}", value.to_bits()),
        TableCellValue::Decimal(value) => format!("d:{value}"),
        TableCellValue::Text { value, .. } => format!("s:{value}"),
        TableCellValue::Bytes { value, .. } => {
            let mut hex = String::with_capacity(value.len() * 2);
            for byte in value {
                let _ = write!(hex, "{byte:02x}");
            }
            format!("x:{hex}")
        }
        TableCellValue::Date(value)
        | TableCellValue::DateTime(value)
        | TableCellValue::Time(value) => format!("t:{value}"),
        TableCellValue::Json { value, .. } => format!("j:{value}"),
    };
    bounded_text(&text, MAX_COMPARE_TEXT_CHARS)
}

/// Whether the two sides share a deterministic single primary key. Only an
/// identical non-empty key permits a row-by-row comparison; a fallback would
/// hash unordered pages and produce invented differences.
fn compare_uses_key_fallback(left_pk: &[String], right_pk: &[String]) -> bool {
    left_pk.is_empty() || right_pk.is_empty() || left_pk != right_pk
}

fn bounded_count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Truncates on a character boundary so metadata cannot produce a partial scalar.
fn bounded_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut result: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    result.push('…');
    result
}

fn bounded_optional(value: Option<&str>, max_chars: usize) -> Option<String> {
    value.map(|value| bounded_text(value, max_chars))
}

#[cfg(test)]
mod tests {
    use std::sync::{atomic::AtomicBool, Arc};

    use super::*;

    fn column_row(
        table: &str,
        column: &str,
        column_type: &str,
        nullable: &str,
        key: &str,
        ordinal: &str,
    ) -> ComparedColumnRow {
        ComparedColumnRow {
            table: Some(table.into()),
            column: Some(column.into()),
            column_type: Some(column_type.into()),
            nullable: Some(nullable.into()),
            column_key: Some(key.into()),
            ordinal: Some(ordinal.into()),
        }
    }

    fn row(key: &str, fingerprint: &str) -> ComparedRow {
        ComparedRow {
            key: key.into(),
            fingerprint: fingerprint.into(),
            preview: format!("id: {key}"),
        }
    }

    #[test]
    fn structure_sql_is_read_only_and_bounded() {
        assert!(query_is_read_only(COMPARE_STRUCTURE_SQL));
        assert!(COMPARE_STRUCTURE_SQL.contains(&format!("LIMIT {MAX_COMPARE_METADATA_ROWS}")));
        assert!(!COMPARE_STRUCTURE_SQL.contains(';'));
    }

    #[test]
    fn count_only_path_is_used_without_a_shared_deterministic_key() {
        assert!(compare_uses_key_fallback(&[], &["id".to_owned()]));
        assert!(compare_uses_key_fallback(&["id".to_owned()], &[]));
        assert!(compare_uses_key_fallback(
            &["id".to_owned()],
            &["other".to_owned()]
        ));
        assert!(!compare_uses_key_fallback(
            &["id".to_owned()],
            &["id".to_owned()]
        ));
        let counts_only = RowComparison {
            counts_only: true,
            key_fallback_used: true,
            truncated: true,
            ..RowComparison::default()
        };
        assert!(counts_only.counts_only);
        assert!(counts_only.samples.is_empty());
        assert_eq!(
            (counts_only.added, counts_only.missing, counts_only.changed),
            (0, 0, 0)
        );
    }

    #[test]
    fn generated_count_sql_is_read_only_and_bounded() {
        assert_eq!(
            compare_count_sql("events").unwrap(),
            "SELECT COUNT(*) FROM `events`"
        );
        assert_eq!(
            compare_count_sql("bad`name").unwrap(),
            "SELECT COUNT(*) FROM `bad``name`"
        );
        assert!(compare_count_sql("").is_err());
        assert!(query_is_read_only(&compare_count_sql("events").unwrap()));
    }

    #[test]
    fn count_cell_decode_stays_bounded() {
        assert_eq!(count_from_cell(&TableCellValue::SignedInteger(42)), 42);
        assert_eq!(count_from_cell(&TableCellValue::SignedInteger(-1)), 0);
        assert_eq!(count_from_cell(&TableCellValue::UnsignedInteger(9)), 9);
        assert_eq!(
            count_from_cell(&TableCellValue::Text {
                value: "17".to_owned(),
                truncated: false,
            }),
            17
        );
        assert_eq!(
            count_from_cell(&TableCellValue::Text {
                value: "nope".to_owned(),
                truncated: false,
            }),
            0
        );
        assert_eq!(count_from_cell(&TableCellValue::Null), 0);
    }

    #[test]
    fn generated_page_sql_is_read_only_and_never_syncs() {
        let sql = compare_page_sql("events", &["id".into(), "tenant_id".into()], 200, 400).unwrap();
        assert!(sql.starts_with("SELECT "));
        assert!(sql.contains("ORDER BY `id`, `tenant_id`"));
        assert!(sql.contains("LIMIT 200 OFFSET 400"));
        for forbidden in [
            "INSERT", "UPDATE", "DELETE", "REPLACE", "CREATE", "ALTER", "DROP", "TRUNCATE",
        ] {
            assert!(!sql.contains(forbidden), "SQL contained {forbidden}: {sql}");
        }
        assert_eq!(
            compare_page_sql("events", &[], 9999, 0).unwrap(),
            "SELECT * FROM `events` LIMIT 200 OFFSET 0"
        );
        assert_eq!(
            compare_page_sql("bad`name", &[], 25, 0).unwrap(),
            "SELECT * FROM `bad``name` LIMIT 25 OFFSET 0"
        );
        assert!(compare_page_sql("", &[], 25, 0).is_err());
    }

    #[test]
    fn page_size_is_clamped_to_existing_browse_sizes() {
        assert_eq!(clamp_compare_page_size(1), 25);
        assert_eq!(clamp_compare_page_size(75), 50);
        assert_eq!(clamp_compare_page_size(100), 100);
        assert_eq!(clamp_compare_page_size(150), 100);
        assert_eq!(clamp_compare_page_size(u32::MAX), 200);
    }

    #[test]
    fn structure_compare_detects_table_and_column_differences() {
        let left = vec![
            column_row("shared", "id", "bigint", "NO", "PRI", "1"),
            column_row("shared", "old", "varchar(20)", "YES", "", "2"),
            column_row("only_left", "id", "bigint", "NO", "PRI", "1"),
        ];
        let right = vec![
            column_row("shared", "id", "int", "NO", "PRI", "1"),
            column_row("shared", "new", "varchar(20)", "YES", "", "2"),
            column_row("only_right", "id", "bigint", "NO", "PRI", "1"),
        ];
        let result = analyze_structure(&left, &right);
        assert_eq!(result.tables_left, 2);
        assert_eq!(result.tables_right, 2);
        assert_eq!(result.tables_common, 1);
        assert_eq!(result.differences.len(), 3);
        assert!(result.differences.iter().any(|finding| finding.kind
            == StructureDifferenceKind::TableOnlyInLeft
            && finding.table == "only_left"));
        assert!(result.differences.iter().any(|finding| finding.kind
            == StructureDifferenceKind::TableOnlyInRight
            && finding.table == "only_right"));
        let shared = result
            .differences
            .iter()
            .find(|finding| finding.table == "shared")
            .unwrap();
        assert_eq!(shared.kind, StructureDifferenceKind::ColumnsDiffer);
        assert!(shared.detail.contains("left only: old"));
        assert!(shared.detail.contains("right only: new"));
        assert!(shared.detail.contains("different: id"));
        assert!(!result.truncated);
    }

    #[test]
    fn structure_findings_and_text_are_hard_bounded() {
        let rows = (0..(MAX_COMPARE_FINDINGS + 20))
            .map(|index| column_row(&format!("t{index:04}"), "id", "bigint", "NO", "PRI", "1"))
            .collect::<Vec<_>>();
        let mut wide = column_row("wide", &"c".repeat(1_000), "bigint", "NO", "PRI", "1");
        wide.column_type = Some("v".repeat(1_000));
        let mut rows_with_wide = rows;
        rows_with_wide.push(wide);
        let result = analyze_structure(&rows_with_wide, &[]);
        assert_eq!(result.differences.len(), MAX_COMPARE_FINDINGS);
        assert!(result.truncated);
        assert!(result
            .differences
            .iter()
            .all(
                |finding| finding.table.chars().count() <= MAX_COMPARE_TEXT_CHARS
                    && finding.detail.chars().count() <= MAX_COMPARE_TEXT_CHARS
            ));
    }

    #[test]
    fn malformed_metadata_is_skipped_without_bogus_findings() {
        let malformed = vec![
            ComparedColumnRow::default(),
            column_row("", "id", "bigint", "NO", "PRI", "1"),
            column_row("t", "", "bigint", "NO", "PRI", "not-a-number"),
        ];
        let result = analyze_structure(&malformed, &[]);
        assert!(result.differences.is_empty());
        assert_eq!(result.tables_left, 0);
    }

    #[test]
    fn row_compare_counts_added_missing_and_changed() {
        let left = vec![
            row("1", "same"),
            row("2", "old-value"),
            row("3", "gone-right"),
        ];
        let right = vec![
            row("1", "same"),
            row("2", "new-value"),
            row("4", "new-right"),
        ];
        let counts = analyze_rows(&left, &right);
        assert_eq!(counts.added, 1);
        assert_eq!(counts.missing, 1);
        assert_eq!(counts.changed, 1);
        assert_eq!(counts.samples.len(), 3);
        assert!(counts
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Added && sample.key == "4"));
        assert!(counts
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Missing && sample.key == "3"));
        assert!(counts
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Changed && sample.key == "2"));
        assert!(!counts.truncated);
    }

    #[test]
    fn row_samples_and_counts_stay_bounded() {
        let left = (0..(MAX_COMPARE_ROWS_PER_SIDE + 5))
            .map(|index| row(&format!("l{index}"), "v"))
            .collect::<Vec<_>>();
        let right = (0..(MAX_COMPARE_ROWS_PER_SIDE + 5))
            .map(|index| row(&format!("r{index}"), "v"))
            .collect::<Vec<_>>();
        let counts = analyze_rows(&left, &right);
        assert_eq!(counts.added, bounded_count(right.len()));
        assert_eq!(counts.missing, bounded_count(left.len()));
        assert_eq!(counts.samples.len(), MAX_COMPARE_SAMPLES);
        assert!(counts.truncated);
    }

    #[test]
    fn missing_or_malformed_primary_key_falls_back_to_whole_row_identity() {
        let columns = vec![
            ColumnDescription {
                name: "id".into(),
                data_type: "bigint".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "name".into(),
                data_type: "varchar(20)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let values = vec![
            TableCellValue::SignedInteger(7),
            TableCellValue::Text {
                value: "seven".into(),
                truncated: false,
            },
        ];
        let with_key = compared_row(&values, &columns, &["id".into()]).unwrap();
        let without_key = compared_row(&values, &columns, &[]).unwrap();
        assert_eq!(with_key.key, "i:7");
        assert!(without_key.key.contains("i:7"));
        assert!(without_key.key.contains("s:seven"));
        assert_eq!(with_key.fingerprint, without_key.fingerprint);
        // A row missing its key column is skipped instead of guessing.
        assert!(compared_row(&values, &columns, &["missing".into()]).is_none());
        assert!(compared_row(&[], &[], &[]).is_none());
    }

    #[tokio::test]
    async fn cancellation_before_pages_reads_nothing() {
        let token = Arc::new(AtomicBool::new(true));
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&fetches);
        let result = collect_bounded_pages::<u32, _, _>(
            MAX_COMPARE_PAGES,
            MAX_COMPARE_ROWS_PER_SIDE,
            &token,
            |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                async { Ok((vec![1, 2, 3], true)) }
            },
        )
        .await
        .unwrap();
        assert!(result.cancelled);
        assert!(result.items.is_empty());
        assert_eq!(fetches.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn paging_stops_at_hard_row_cap_and_marks_truncation() {
        let token = AtomicBool::new(false);
        let result = collect_bounded_pages::<u32, _, _>(MAX_COMPARE_PAGES, 5, &token, |_| async {
            Ok((vec![1, 2, 3], true))
        })
        .await
        .unwrap();
        assert_eq!(result.items, vec![1, 2, 3, 1, 2]);
        assert!(result.truncated);
        assert!(!result.cancelled);
    }

    #[tokio::test]
    async fn paging_stops_early_on_short_page() {
        let token = AtomicBool::new(false);
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&fetches);
        let result = collect_bounded_pages::<u32, _, _>(MAX_COMPARE_PAGES, 50, &token, |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Ok((vec![1], false)) }
        })
        .await
        .unwrap();
        assert_eq!(result.items, vec![1]);
        assert_eq!(fetches.load(Ordering::Relaxed), 1);
        assert!(!result.truncated);
    }

    #[test]
    fn column_cap_and_duplicate_columns_are_handled() {
        let mut rows = (0..(MAX_COMPARE_COLUMNS_PER_TABLE + 6))
            .map(|index| column_row("t", &format!("c{index:03}"), "int", "NO", "", "1"))
            .collect::<Vec<_>>();
        rows.push(column_row("t", "c000", "bigint", "YES", "", "1"));
        let grouped = group_columns(&rows);
        assert_eq!(grouped.len(), 1);
        let columns = &grouped["t"];
        assert_eq!(columns.len(), MAX_COMPARE_COLUMNS_PER_TABLE);
        assert_eq!(columns["c000"].column_type, "bigint");
        assert_eq!(columns["c000"].nullable, "YES");
        assert!(!columns.contains_key("c069"));
    }

    #[test]
    fn column_difference_detail_names_each_disjoint_group() {
        let left = vec![
            column_row("t", "left_only", "int", "NO", "", "1"),
            column_row("t", "changed", "int", "NO", "", "2"),
        ];
        let right = vec![
            column_row("t", "right_only", "int", "NO", "", "1"),
            column_row("t", "changed", "bigint", "NO", "", "2"),
        ];
        let detail = column_difference_detail(
            group_columns(&left).get("t").expect("left table"),
            group_columns(&right).get("t").expect("right table"),
        );
        assert_eq!(
            detail,
            "left only: left_only; right only: right_only; different: changed"
        );
        let identical = vec![column_row("t", "id", "int", "NO", "PRI", "1")];
        let grouped = group_columns(&identical);
        assert_eq!(column_difference_detail(&grouped["t"], &grouped["t"]), "");
    }

    #[test]
    fn metadata_row_cap_marks_truncation_and_ignores_excess_tables() {
        let rows = (0..(MAX_COMPARE_METADATA_ROWS + 2))
            .map(|index| column_row(&format!("t{index:05}"), "id", "int", "NO", "PRI", "1"))
            .collect::<Vec<_>>();
        let result = analyze_structure(&rows, &[]);
        assert!(result.truncated);
        assert_eq!(result.rows_examined, bounded_count(rows.len()));
        assert_eq!(result.tables_left, bounded_count(MAX_COMPARE_METADATA_ROWS));
        assert_eq!(result.differences.len(), MAX_COMPARE_FINDINGS);
    }

    #[test]
    fn count_decode_covers_every_cell_variant() {
        assert_eq!(count_from_cell(&TableCellValue::Boolean(true)), 0);
        assert_eq!(count_from_cell(&TableCellValue::FloatingPoint(1.5)), 0);
        assert_eq!(count_from_cell(&TableCellValue::Decimal("12".into())), 0);
        assert_eq!(
            count_from_cell(&TableCellValue::Bytes {
                value: vec![1],
                truncated: false
            }),
            0
        );
        assert_eq!(
            count_from_cell(&TableCellValue::Date("2020-01-01".into())),
            0
        );
        assert_eq!(
            count_from_cell(&TableCellValue::Json {
                value: "1".into(),
                truncated: false
            }),
            0
        );
        assert_eq!(
            count_from_cell(&TableCellValue::UnsignedInteger(u64::MAX)),
            u32::MAX
        );
        assert_eq!(
            count_from_cell(&TableCellValue::Text {
                value: u64::MAX.to_string(),
                truncated: false
            }),
            u32::MAX
        );
        assert_eq!(
            count_from_cell(&TableCellValue::Text {
                value: "99999999999999999999999".into(),
                truncated: false
            }),
            0
        );
    }

    #[test]
    fn cell_identity_covers_every_typed_value() {
        assert_eq!(cell_identity(&TableCellValue::Null), "<null>");
        assert_eq!(cell_identity(&TableCellValue::Boolean(false)), "b:false");
        assert_eq!(cell_identity(&TableCellValue::SignedInteger(-7)), "i:-7");
        assert_eq!(cell_identity(&TableCellValue::UnsignedInteger(9)), "u:9");
        assert_eq!(
            cell_identity(&TableCellValue::FloatingPoint(1.0)),
            format!("f:{:016x}", 1.0_f64.to_bits())
        );
        assert_eq!(
            cell_identity(&TableCellValue::Decimal("1.20".into())),
            "d:1.20"
        );
        assert_eq!(
            cell_identity(&TableCellValue::Text {
                value: "x".into(),
                truncated: true
            }),
            "s:x"
        );
        assert_eq!(
            cell_identity(&TableCellValue::Bytes {
                value: vec![0x00, 0xff],
                truncated: false
            }),
            "x:00ff"
        );
        assert_eq!(
            cell_identity(&TableCellValue::Date("2020-01-01".into())),
            "t:2020-01-01"
        );
        assert_eq!(
            cell_identity(&TableCellValue::DateTime("2020-01-01 01:02:03".into())),
            "t:2020-01-01 01:02:03"
        );
        assert_eq!(
            cell_identity(&TableCellValue::Time("01:02:03".into())),
            "t:01:02:03"
        );
        assert_eq!(
            cell_identity(&TableCellValue::Json {
                value: "{}".into(),
                truncated: false
            }),
            "j:{}"
        );
    }

    #[test]
    fn row_fingerprint_preview_and_key_are_bounded() {
        let columns = vec![
            ColumnDescription {
                name: "ID".into(),
                data_type: "int".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "label".into(),
                data_type: "text".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let values = vec![
            TableCellValue::SignedInteger(7),
            TableCellValue::Text {
                value: "x".repeat(MAX_COMPARE_TEXT_CHARS + 40),
                truncated: true,
            },
        ];
        let compared = compared_row(&values, &columns, &["id".into()]).expect("row has a key");
        assert_eq!(
            compared.key, "i:7",
            "primary-key names match case-insensitively"
        );
        assert!(
            compared.fingerprint.chars().count() <= MAX_COMPARE_FINGERPRINT_CHARS,
            "fingerprint must stay bounded"
        );
        assert_eq!(compared.preview.chars().count(), MAX_COMPARE_TEXT_CHARS);
        assert!(compared.preview.ends_with('…'));
        assert!(compared_row(&values[..1], &columns, &[]).is_none());
    }

    #[test]
    fn bounded_text_truncates_on_character_boundaries() {
        assert_eq!(bounded_text("abc", 3), "abc");
        let wide = "é".repeat(MAX_COMPARE_TEXT_CHARS + 10);
        let bounded = bounded_text(&wide, MAX_COMPARE_TEXT_CHARS);
        assert_eq!(bounded.chars().count(), MAX_COMPARE_TEXT_CHARS);
        assert!(bounded.ends_with('…'));
        assert_eq!(bounded_optional(None, 4), None);
    }

    #[test]
    fn page_sql_quotes_key_columns_and_clamps_the_limit() {
        assert_eq!(
            compare_page_sql("weird names", &["or der".into(), "a`b".into()], 25, 0).unwrap(),
            "SELECT * FROM `weird names` ORDER BY `or der`, `a``b` LIMIT 25 OFFSET 0"
        );
        assert_eq!(
            compare_page_sql("events", &[], 0, 7).unwrap(),
            "SELECT * FROM `events` LIMIT 25 OFFSET 7"
        );
        assert!(compare_page_sql("", &[], 25, 0).is_err());
    }

    #[tokio::test]
    async fn bounded_paging_propagates_fetch_errors() {
        let token = AtomicBool::new(false);
        let error = collect_bounded_pages::<u32, _, _>(3, 10, &token, |_| async {
            Err(ConnectorError::InvalidQuery)
        })
        .await
        .unwrap_err();
        assert_eq!(error, ConnectorError::InvalidQuery);
    }

    #[tokio::test]
    async fn bounded_paging_stops_at_the_page_limit_without_truncation() {
        let token = AtomicBool::new(false);
        let result = collect_bounded_pages::<u32, _, _>(2, 50, &token, |page| async move {
            Ok((vec![bounded_count(page)], true))
        })
        .await
        .unwrap();
        assert_eq!(result.items, vec![0, 1]);
        assert!(!result.truncated);
        assert!(!result.cancelled);
    }

    #[tokio::test]
    async fn an_exact_item_cap_keeps_all_pages_without_truncation() {
        let token = AtomicBool::new(false);
        let result = collect_bounded_pages::<u32, _, _>(3, 3, &token, |_| async {
            Ok((vec![1, 2, 3], true))
        })
        .await
        .unwrap();
        assert_eq!(result.items, vec![1, 2, 3]);
        assert!(!result.truncated);
    }

    #[tokio::test]
    async fn cancellation_between_pages_keeps_only_the_completed_page() {
        let token = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&token);
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&fetches);
        let result = collect_bounded_pages::<u32, _, _>(4, 50, &token, |page| {
            calls.fetch_add(1, Ordering::Relaxed);
            let flag = Arc::clone(&flag);
            async move {
                if page == 0 {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok((vec![bounded_count(page)], true))
            }
        })
        .await
        .unwrap();
        assert!(result.cancelled);
        assert_eq!(result.items, vec![0]);
        assert_eq!(fetches.load(Ordering::Relaxed), 1);
    }
}

#[cfg(test)]
mod live_tests {
    use std::{
        env,
        sync::atomic::AtomicBool,
        time::{SystemTime, UNIX_EPOCH},
    };

    use my_dbms_domain::{AccessMode, ConnectionConfig, QueryRequest, TlsMode};

    use super::*;
    use crate::{DatabaseExplorer, MySqlExplorer};

    const FIXTURE_DB: &str = "mydbms_it";
    const EXTRA_DB: &str = "mydbms_it_extra";

    fn env_or(name: &str, fallback: &str) -> String {
        env::var(name).unwrap_or_else(|_| fallback.to_owned())
    }

    fn live_config() -> ConnectionConfig {
        ConnectionConfig {
            host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
            port: env::var("MYSQL_TEST_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(13_306),
            username: env_or("MYSQL_TEST_USERNAME", "root"),
            password: env_or("MYSQL_TEST_PASSWORD", "mydbms-test"),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Disabled,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        }
    }

    async fn live_explorer() -> MySqlExplorer {
        MySqlExplorer::connect(&live_config())
            .await
            .expect("seeded MySQL should accept the connection")
    }

    async fn run_ddl(explorer: &MySqlExplorer, sql: String) {
        explorer
            .execute_query(FIXTURE_DB, &QueryRequest { sql, row_limit: 1 })
            .await
            .expect("DDL statement should run on the read-write profile");
    }

    #[tokio::test]
    #[ignore = "requires seeded live MySQL (MYSQL_TEST_*)"]
    async fn live_structure_compares_the_two_seeded_databases() {
        let explorer = live_explorer().await;
        let comparison = explorer
            .compare_structure(FIXTURE_DB, EXTRA_DB)
            .await
            .expect("structure metadata is readable");
        // The primary fixture seeds 13 base tables and one view.
        assert_eq!(comparison.tables_left, 13);
        assert_eq!(comparison.tables_right, 1);
        assert_eq!(comparison.tables_common, 0);
        assert!(!comparison.truncated);
        assert!(comparison.rows_examined > 0);
        assert!(comparison.differences.iter().any(|finding| {
            finding.kind == StructureDifferenceKind::TableOnlyInRight && finding.table == "lonely"
        }));
        assert!(comparison.differences.iter().any(|finding| {
            finding.kind == StructureDifferenceKind::TableOnlyInLeft
                && finding.table == "types_kitchen"
        }));
        assert!(comparison
            .differences
            .iter()
            .all(|finding| finding.kind != StructureDifferenceKind::ColumnsDiffer));

        let reversed = explorer
            .compare_structure(EXTRA_DB, FIXTURE_DB)
            .await
            .expect("reverse comparison is readable");
        assert_eq!(reversed.tables_left, 1);
        assert_eq!(reversed.tables_common, 0);
        assert!(reversed.differences.iter().any(|finding| {
            finding.kind == StructureDifferenceKind::TableOnlyInLeft && finding.table == "lonely"
        }));
    }

    #[tokio::test]
    #[ignore = "requires seeded live MySQL (MYSQL_TEST_*)"]
    async fn live_compare_rejects_bad_identifiers_and_maps_connection_failures() {
        let explorer = live_explorer().await;
        assert_eq!(
            explorer
                .compare_structure("", FIXTURE_DB)
                .await
                .unwrap_err(),
            ConnectorError::InvalidIdentifier { kind: "database" }
        );
        assert_eq!(
            explorer
                .compare_structure(FIXTURE_DB, "")
                .await
                .unwrap_err(),
            ConnectorError::InvalidIdentifier { kind: "database" }
        );
        assert_eq!(
            explorer
                .compare_table_rows(FIXTURE_DB, FIXTURE_DB, "", 100, &AtomicBool::new(false))
                .await
                .unwrap_err(),
            ConnectorError::InvalidIdentifier { kind: "table" }
        );
        explorer.pool_for_test().close().await;
        assert_eq!(
            explorer
                .compare_structure(FIXTURE_DB, EXTRA_DB)
                .await
                .unwrap_err(),
            ConnectorError::ConnectionFailed {
                operation: "compare structure metadata"
            }
        );
        assert_eq!(
            explorer
                .compare_table_rows(
                    FIXTURE_DB,
                    FIXTURE_DB,
                    "created_ts",
                    100,
                    &AtomicBool::new(false)
                )
                .await
                .unwrap_err(),
            ConnectorError::ConnectionFailed {
                operation: "describe primary key"
            }
        );
    }

    #[tokio::test]
    #[ignore = "requires seeded live MySQL (MYSQL_TEST_*)"]
    async fn live_row_compare_uses_shared_key_or_bounded_counts_only() {
        let explorer = live_explorer().await;
        let token = AtomicBool::new(false);
        let identical = explorer
            .compare_table_rows(FIXTURE_DB, FIXTURE_DB, "created_ts", 100, &token)
            .await
            .expect("same-table comparison is readable");
        assert_eq!((identical.left_rows, identical.right_rows), (3, 3));
        assert_eq!(
            (identical.added, identical.missing, identical.changed),
            (0, 0, 0)
        );
        assert!(!identical.key_fallback_used);
        assert!(!identical.counts_only);
        assert!(!identical.truncated);
        assert!(!identical.cancelled);
        assert!(identical.samples.is_empty());

        let counts_only = explorer
            .compare_table_rows(FIXTURE_DB, FIXTURE_DB, "no_pk", 100, &token)
            .await
            .expect("a missing shared key falls back to counts");
        assert_eq!((counts_only.left_rows, counts_only.right_rows), (3, 3));
        assert_eq!(
            (counts_only.added, counts_only.missing, counts_only.changed),
            (0, 0, 0)
        );
        assert!(counts_only.key_fallback_used);
        assert!(counts_only.counts_only);
        assert!(counts_only.truncated);
        assert!(!counts_only.cancelled);
        assert!(counts_only.samples.is_empty());

        let cancelled = explorer
            .compare_table_rows(
                FIXTURE_DB,
                FIXTURE_DB,
                "created_ts",
                100,
                &AtomicBool::new(true),
            )
            .await
            .expect("cancellation is a successful empty comparison");
        assert!(cancelled.cancelled);
        assert_eq!((cancelled.left_rows, cancelled.right_rows), (0, 0));
        assert!(!cancelled.counts_only);

        let cancelled_counts = explorer
            .compare_table_rows(FIXTURE_DB, FIXTURE_DB, "no_pk", 100, &AtomicBool::new(true))
            .await
            .expect("cancellation short-circuits the counts-only path");
        assert!(cancelled_counts.cancelled);
        assert!(cancelled_counts.counts_only);
        assert_eq!(
            (cancelled_counts.left_rows, cancelled_counts.right_rows),
            (0, 0)
        );
    }

    #[tokio::test]
    #[ignore = "requires seeded live MySQL (MYSQL_TEST_*)"]
    async fn live_row_compare_reports_added_missing_and_changed_across_databases() {
        let explorer = live_explorer().await;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock is after epoch")
            .as_nanos();
        let temporary_db = format!("mydbms_it_cmp_{}_{}", std::process::id(), nanos);
        assert!(temporary_db.len() <= 64);
        run_ddl(
            &explorer,
            format!("CREATE DATABASE `{temporary_db}` CHARACTER SET utf8mb4"),
        )
        .await;
        run_ddl(
            &explorer,
            format!(
                "CREATE TABLE `{temporary_db}`.`created_ts` (id INT NOT NULL, label VARCHAR(50) NULL, timecreated DATETIME NULL, updated_at DATETIME NULL, PRIMARY KEY (id))"
            ),
        )
        .await;
        run_ddl(
            &explorer,
            format!(
                "INSERT INTO `{temporary_db}`.`created_ts` (id, label, timecreated, updated_at) VALUES \
                 (1, 'oldest', '2020-01-01 00:00:00', '2021-01-01 00:00:00'), \
                 (2, 'CHANGED', '2022-06-15 12:30:00', '2023-01-01 00:00:00'), \
                 (4, 'new', NULL, NULL)"
            ),
        )
        .await;
        let token = AtomicBool::new(false);
        let comparison = explorer
            .compare_table_rows(FIXTURE_DB, &temporary_db, "created_ts", 100, &token)
            .await;
        run_ddl(&explorer, format!("DROP DATABASE `{temporary_db}`")).await;
        let comparison = comparison.expect("temporary database comparison is readable");
        assert_eq!((comparison.left_rows, comparison.right_rows), (3, 3));
        assert_eq!(
            (comparison.added, comparison.missing, comparison.changed),
            (1, 1, 1)
        );
        assert_eq!(comparison.samples.len(), 3);
        assert!(comparison
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Added && sample.key == "i:4"));
        assert!(comparison
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Missing && sample.key == "i:3"));
        assert!(comparison
            .samples
            .iter()
            .any(|sample| sample.kind == RowDifferenceKind::Changed && sample.key == "i:2"));
        assert!(!comparison.key_fallback_used);
        assert!(!comparison.counts_only);
        assert!(!comparison.cancelled);
    }

    #[tokio::test]
    #[ignore = "requires seeded live MySQL (MYSQL_TEST_*)"]
    async fn live_generated_count_sql_reads_the_real_row_count() {
        let explorer = live_explorer().await;
        let sql = compare_count_sql("created_ts").expect("valid table");
        assert!(query_is_read_only(&sql));
        let page = explorer
            .execute_query(FIXTURE_DB, &QueryRequest { sql, row_limit: 1 })
            .await
            .expect("COUNT(*) is readable");
        assert_eq!(count_from_cell(page.rows[0].first().expect("one cell")), 3);
    }
}
