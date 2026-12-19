//! Bounded, read-only data-quality profiling of one user-picked column.
//!
//! Nothing here starts on its own: an explicit user action supplies the current
//! table context and the picked column. Every metric is one bounded `SELECT`
//! over a derived sample of at most [`MAX_PROFILE_SAMPLE_ROWS`] rows, using the
//! same filter clauses as the visible browse page. The engine never writes
//! results to durable state and never executes the copyable SQL it reports.

use std::{
    fmt::Write as _,
    sync::atomic::{AtomicBool, Ordering},
};

use my_dbms_domain::{QueryRequest, TableFilter};

use crate::{
    build_filter_clause, inline_query_parameters, mysql_string_literal, query_is_read_only,
    quote_identifier, validate_identifier, validate_query_request, validated_column,
    ColumnDescription, ConnectorError, ForeignKeyDescription, MySqlExplorer, TableCellValue,
};

/// Maximum rows read for one profile. When this many rows match, the profile is
/// reported as sampled even if exactly this many rows existed: the engine cannot
/// distinguish "exactly the cap" from "more than the cap" without another read.
pub const MAX_PROFILE_SAMPLE_ROWS: u64 = 100_000;
/// Hard cap on every text value returned to the UI.
pub const MAX_PROFILE_TEXT_CHARS: usize = 160;
/// Hard cap on generated SQL, including inlined filter values. Keeps one
/// profile request bounded well below the ad-hoc query text limit.
pub const MAX_PROFILE_SQL_CHARS: usize = 8_192;
/// Hard cap on metrics returned by one profile.
pub const MAX_PROFILE_METRICS: usize = 6;
/// Hard cap on table columns considered by the no-primary-key duplicate check.
pub const MAX_PROFILE_KEY_COLUMNS: usize = 32;

/// The metrics this phase can produce, in display order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataQualityMetricKind {
    NullPercent,
    DistinctCount,
    Minimum,
    Maximum,
    Duplicates,
    DuplicateKey,
}

impl DataQualityMetricKind {
    /// Stable machine-readable identity used by the app for copy-button keys.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::NullPercent => "nullPercent",
            Self::DistinctCount => "distinctCount",
            Self::Minimum => "minimum",
            Self::Maximum => "maximum",
            Self::Duplicates => "duplicates",
            Self::DuplicateKey => "duplicateKey",
        }
    }

    /// Short human-readable label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NullPercent => "NULL %",
            Self::DistinctCount => "Distinct values",
            Self::Minimum => "Minimum",
            Self::Maximum => "Maximum",
            Self::Duplicates => "Duplicate rows",
            Self::DuplicateKey => "Duplicate key candidates",
        }
    }

    const fn all() -> [Self; MAX_PROFILE_METRICS] {
        [
            Self::NullPercent,
            Self::DistinctCount,
            Self::Minimum,
            Self::Maximum,
            Self::Duplicates,
            Self::DuplicateKey,
        ]
    }
}

/// One computed metric and the exact statement used to compute it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataQualityMetric {
    pub kind: DataQualityMetricKind,
    pub label: String,
    /// Bounded display value. Empty when `available` is false.
    pub value: String,
    /// Exact SQL string, copyable by the UI and never executed by it.
    pub sql: String,
    /// False when the metric does not apply (for example the duplicate-key
    /// check on a table that already has a primary key).
    pub available: bool,
}

/// Process-lifetime result of one explicit profile. Never persisted and never
/// stored in the F-032 retained table cache.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ColumnDataQualityProfile {
    pub database: String,
    pub table: String,
    pub column: String,
    /// True only when strictly fewer than the sample cap matched, so the whole
    /// matching set was observed.
    pub exact: bool,
    /// Rows actually read into the sample.
    pub sampled_rows: u32,
    /// The bounded sample statement, copyable by the UI.
    pub sample_sql: String,
    pub metrics: Vec<DataQualityMetric>,
    /// True when the caller's cancellation token was observed between metrics.
    pub cancelled: bool,
    /// True when a text value, metric count, or SQL length was capped.
    pub truncated: bool,
}

/// Borrowed context for one profile request. All inputs are validated before
/// any SQL is produced or executed.
#[derive(Clone, Copy, Debug)]
pub struct DataQualityInput<'a> {
    pub database: &'a str,
    pub table: &'a str,
    pub column: &'a str,
    pub columns: &'a [ColumnDescription],
    pub filters: &'a [TableFilter],
    /// Derived from live table metadata by the caller, not from a user string.
    pub has_primary_key: bool,
}

/// Reports whether a sample of `sampled_rows` covers the whole matching set.
/// Exactly the cap is conservatively treated as sampled.
#[must_use]
pub const fn sample_is_exact(sampled_rows: u64) -> bool {
    sampled_rows < MAX_PROFILE_SAMPLE_ROWS
}

/// Validates the request context before any SQL is built.
fn validate_input(input: &DataQualityInput<'_>) -> Result<(), ConnectorError> {
    validate_identifier(input.database, "database")?;
    validate_identifier(input.table, "table")?;
    validate_identifier(input.column, "column")?;
    validated_column(input.columns, input.column)?;
    if input.columns.len() > MAX_PROFILE_KEY_COLUMNS {
        return Err(ConnectorError::BoundExceeded {
            kind: "profile key columns",
            // Constant is a small usize literal; try_from keeps the bound
            // explicit instead of relying on a truncating cast.
            maximum: u32::try_from(MAX_PROFILE_KEY_COLUMNS).unwrap_or(u32::MAX),
        });
    }
    Ok(())
}

/// Builds the browse filters as a fully inlined SQL fragment. Inlining keeps the
/// generated metric statements directly copyable and executable; every value is
/// escaped by the same quote-aware `MySQL` literal writer used by page-SQL copy.
fn inlined_filter_clause(
    columns: &[ColumnDescription],
    filters: &[TableFilter],
) -> Result<String, ConnectorError> {
    let (clause, values) = build_filter_clause(columns, filters)?;
    if clause.is_empty() {
        return Ok(String::new());
    }
    let literals = values
        .iter()
        .map(|value| mysql_string_literal(value))
        .collect::<Vec<_>>();
    Ok(inline_query_parameters(&clause, &literals))
}

/// Returns the bounded, copyable sample statement for one request. The sampled
/// column is aliased so every metric can reference the same `dq_value` name.
///
/// # Errors
///
/// Returns a stable connector error for an invalid context, a filter that
/// cannot be validated against the table columns, or a statement that exceeds
/// the SQL bound or fails the read-only policy gate.
pub fn sample_select_sql(input: &DataQualityInput<'_>) -> Result<String, ConnectorError> {
    validate_input(input)?;
    let where_clause = inlined_filter_clause(input.columns, input.filters)?;
    let mut sql = format!(
        "SELECT {} AS dq_value FROM {}.{}{}",
        quote_identifier(input.column),
        quote_identifier(input.database),
        quote_identifier(input.table),
        where_clause
    );
    let _ = write!(sql, " LIMIT {MAX_PROFILE_SAMPLE_ROWS}");
    check_sql_bounds(&sql)?;
    Ok(sql)
}

/// Builds the bounded derived sample used only by the duplicate-key check.
///
/// Unlike [`sample_select_sql`], this projects every candidate key column so
/// the outer `GROUP BY` references columns that actually exist in the derived
/// table (the generic sample exposes only `dq_value`, which made `MySQL` reject
/// the statement with error 1054). The picked column is additionally aliased
/// as `dq_value` for consistency with the other metrics.
///
/// # Errors
///
/// Returns [`ConnectorError::InvalidQuery`] when there are no key columns,
/// otherwise the same validation and bound errors as [`sample_select_sql`].
fn duplicate_key_sample_sql(input: &DataQualityInput<'_>) -> Result<String, ConnectorError> {
    if input.columns.is_empty() {
        return Err(ConnectorError::InvalidQuery);
    }
    validate_input(input)?;
    let mut projection = input
        .columns
        .iter()
        .map(|column| quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = write!(
        projection,
        ", {} AS dq_value",
        quote_identifier(input.column)
    );
    let where_clause = inlined_filter_clause(input.columns, input.filters)?;
    let mut sql = format!(
        "SELECT {projection} FROM {}.{}{}",
        quote_identifier(input.database),
        quote_identifier(input.table),
        where_clause
    );
    let _ = write!(sql, " LIMIT {MAX_PROFILE_SAMPLE_ROWS}");
    check_sql_bounds(&sql)?;
    Ok(sql)
}

fn check_sql_bounds(sql: &str) -> Result<(), ConnectorError> {
    if sql.len() > MAX_PROFILE_SQL_CHARS || !query_is_read_only(sql) {
        return Err(ConnectorError::InvalidQuery);
    }
    Ok(())
}

/// Returns the exact, copyable SQL for one metric.
///
/// # Errors
///
/// Returns a validation or bound error for an invalid context or a filter set
/// whose inlined SQL exceeds the statement cap.
pub fn metric_sql(
    input: &DataQualityInput<'_>,
    kind: DataQualityMetricKind,
) -> Result<String, ConnectorError> {
    let sample = sample_select_sql(input)?;
    let derived = format!("({sample}) AS dq_sample");
    let sql = match kind {
        DataQualityMetricKind::NullPercent => format!(
            "SELECT COUNT(*) AS dq_rows, \
             COALESCE(SUM(CASE WHEN dq_value IS NULL THEN 1 ELSE 0 END), 0) AS dq_nulls \
             FROM {derived}"
        ),
        DataQualityMetricKind::DistinctCount => {
            format!("SELECT COUNT(DISTINCT dq_value) AS dq_distinct FROM {derived}")
        }
        DataQualityMetricKind::Minimum => format!(
            "SELECT LEFT(CAST(MIN(dq_value) AS CHAR), {MAX_PROFILE_TEXT_CHARS}) AS dq_min FROM {derived}"
        ),
        DataQualityMetricKind::Maximum => format!(
            "SELECT LEFT(CAST(MAX(dq_value) AS CHAR), {MAX_PROFILE_TEXT_CHARS}) AS dq_max FROM {derived}"
        ),
        DataQualityMetricKind::Duplicates => format!(
            "SELECT COUNT(dq_value) - COUNT(DISTINCT dq_value) AS dq_duplicates FROM {derived}"
        ),
        DataQualityMetricKind::DuplicateKey => {
            let keys = input
                .columns
                .iter()
                .map(|column| quote_identifier(&column.name))
                .collect::<Vec<_>>()
                .join(", ");
            if keys.is_empty() {
                return Err(ConnectorError::InvalidQuery);
            }
            let key_sample = duplicate_key_sample_sql(input)?;
            format!(
                "SELECT COUNT(*) AS dq_duplicate_keys FROM \
                 (SELECT 1 FROM ({key_sample}) AS dq_sample GROUP BY {keys} HAVING COUNT(*) > 1) AS dq_dupes"
            )
        }
    };
    check_sql_bounds(&sql)?;
    Ok(sql)
}

fn bounded_text(value: String) -> (String, bool) {
    if value.chars().count() <= MAX_PROFILE_TEXT_CHARS {
        return (value, false);
    }
    (value.chars().take(MAX_PROFILE_TEXT_CHARS).collect(), true)
}

fn cell_u64(cell: &TableCellValue) -> Option<u64> {
    match cell {
        TableCellValue::UnsignedInteger(value) => Some(*value),
        TableCellValue::SignedInteger(value) => u64::try_from(*value).ok(),
        TableCellValue::Text { value, .. }
        | TableCellValue::Decimal(value)
        | TableCellValue::Date(value)
        | TableCellValue::DateTime(value)
        | TableCellValue::Time(value)
        | TableCellValue::Json { value, .. } => value.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn cell_text(cell: &TableCellValue) -> (String, bool) {
    let value = match cell {
        TableCellValue::Null | TableCellValue::Bytes { .. } => String::new(),
        TableCellValue::Boolean(value) => value.to_string(),
        TableCellValue::SignedInteger(value) => value.to_string(),
        TableCellValue::UnsignedInteger(value) => value.to_string(),
        TableCellValue::FloatingPoint(value) => value.to_string(),
        TableCellValue::Decimal(value)
        | TableCellValue::Text { value, .. }
        | TableCellValue::Date(value)
        | TableCellValue::DateTime(value)
        | TableCellValue::Time(value)
        | TableCellValue::Json { value, .. } => value.clone(),
    };
    bounded_text(value)
}

/// Pure conversion from one decoded metric row into a display value. Kept
/// public so contract tests can exercise bounds without a live database.
#[must_use]
pub fn metric_value(kind: DataQualityMetricKind, row: &[TableCellValue]) -> (String, bool) {
    match kind {
        DataQualityMetricKind::NullPercent => {
            // Both counts come from a sample bounded by MAX_PROFILE_SAMPLE_ROWS;
            // u32 -> f64 is exact (52-bit mantissa), so the percentage is stable.
            let rows =
                u32::try_from(row.first().and_then(cell_u64).unwrap_or(0)).unwrap_or(u32::MAX);
            let nulls =
                u32::try_from(row.get(1).and_then(cell_u64).unwrap_or(0)).unwrap_or(u32::MAX);
            let percent = if rows == 0 {
                0.0
            } else {
                f64::from(nulls) * 100.0 / f64::from(rows)
            };
            (format!("{percent:.2}%"), false)
        }
        DataQualityMetricKind::Minimum | DataQualityMetricKind::Maximum => row
            .first()
            .map_or_else(|| (String::new(), false), cell_text),
        DataQualityMetricKind::DistinctCount
        | DataQualityMetricKind::Duplicates
        | DataQualityMetricKind::DuplicateKey => {
            let value = row.first().and_then(cell_u64).unwrap_or(0);
            (value.to_string(), false)
        }
    }
}

/// Records the result of one metric query into the profile.
fn apply_metric(
    profile: &mut ColumnDataQualityProfile,
    kind: DataQualityMetricKind,
    sql: String,
    row: &[TableCellValue],
    available: bool,
) {
    if profile.metrics.len() >= MAX_PROFILE_METRICS {
        profile.truncated = true;
        return;
    }
    let (value, value_truncated) = if available {
        metric_value(kind, row)
    } else {
        (String::new(), false)
    };
    profile.truncated |= value_truncated;
    profile.metrics.push(DataQualityMetric {
        kind,
        label: kind.label().to_owned(),
        value,
        sql,
        available,
    });
}

/// The metrics that will actually issue a query for this request. The
/// duplicate-key check is skipped when the table already has a primary key;
/// its result line is still emitted with `available = false` so the UI can
/// explain why it does not apply.
fn metrics_to_execute(input: &DataQualityInput<'_>) -> Vec<DataQualityMetricKind> {
    DataQualityMetricKind::all()
        .into_iter()
        .filter(|kind| *kind != DataQualityMetricKind::DuplicateKey || !input.has_primary_key)
        .collect()
}

/// One bounded orphan-count result for a single-column foreign key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrphanForeignKeyCount {
    pub column: String,
    pub referenced_table: String,
    pub referenced_column: String,
    /// Rows in the sample whose foreign key is non-null with no parent match.
    pub orphans: u32,
    /// True only when strictly fewer non-null rows than the cap were sampled.
    pub exact: bool,
    /// Non-null child rows observed in the bounded sample.
    pub sampled_rows: u32,
    /// Exact SQL used for this count, copyable by the UI.
    pub sql: String,
}

/// Only unambiguous, same-schema, single-column relations are eligible. The
/// cached `ForeignKeyDescription` already excludes composite and ambiguous keys;
/// the identifier checks here also reject cross-schema targets.
#[must_use]
pub fn eligible_foreign_key(key: &ForeignKeyDescription) -> bool {
    [
        key.column.as_str(),
        key.referenced_table.as_str(),
        key.referenced_column.as_str(),
    ]
    .iter()
    .all(|name| !name.is_empty() && name.len() <= 64 && !name.contains('.'))
}

/// Builds one bounded orphan check over the same filtered sample as F-108. The
/// child sample reads at most [`MAX_PROFILE_SAMPLE_ROWS`] rows; the parent side
/// is an indexed `LEFT JOIN`, so no second unbounded result is buffered.
///
/// # Errors
///
/// Returns a stable connector error for an invalid context, an ineligible key,
/// or SQL that fails the bound or read-only policy gate.
pub fn orphan_fk_sql(
    input: &DataQualityInput<'_>,
    key: &ForeignKeyDescription,
) -> Result<String, ConnectorError> {
    validate_input(input)?;
    if !eligible_foreign_key(key) {
        return Err(ConnectorError::InvalidIdentifier {
            kind: "foreign key",
        });
    }
    let child_input = DataQualityInput {
        column: &key.column,
        ..*input
    };
    let sample = sample_select_sql(&child_input)?;
    let sql = format!(
        "SELECT COUNT(*) AS dq_orphans, COUNT(child.dq_value) AS dq_rows \
         FROM ({sample}) AS child \
         LEFT JOIN {}.{} AS parent ON parent.{} = child.dq_value \
         WHERE child.dq_value IS NOT NULL AND parent.{} IS NULL",
        quote_identifier(input.database),
        quote_identifier(&key.referenced_table),
        quote_identifier(&key.referenced_column),
        quote_identifier(&key.referenced_column),
    );
    check_sql_bounds(&sql)?;
    Ok(sql)
}

fn bounded_count(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

impl MySqlExplorer {
    /// Profiles one column of the current table over a 100,000-row sample of
    /// the current browse filters. Call only from an explicit user action on a
    /// worker thread. `cancelled` is checked between metric statements; the
    /// caller may also issue `KILL QUERY` through the FFI cancellation path.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for invalid context, a failed policy
    /// gate, or a failed or timed-out metric query.
    pub async fn profile_column_data_quality(
        &self,
        input: DataQualityInput<'_>,
        cancelled: &AtomicBool,
        capture_slot: Option<&std::sync::Arc<std::sync::Mutex<Option<u64>>>>,
    ) -> Result<ColumnDataQualityProfile, ConnectorError> {
        validate_input(&input)?;
        let sample_sql = sample_select_sql(&input)?;
        let mut profile = ColumnDataQualityProfile {
            database: bounded_text(input.database.to_owned()).0,
            table: bounded_text(input.table.to_owned()).0,
            column: bounded_text(input.column.to_owned()).0,
            sample_sql,
            ..ColumnDataQualityProfile::default()
        };

        let executable = metrics_to_execute(&input);
        for kind in DataQualityMetricKind::all() {
            if cancelled.load(Ordering::Relaxed) {
                profile.cancelled = true;
                break;
            }
            let available = executable.contains(&kind);
            let sql = metric_sql(&input, kind)?;
            if !available {
                // Keep the metric line (with its copyable SQL) in the result so
                // the UI can explain why it does not apply, but never run a
                // query for an inapplicable metric.
                apply_metric(&mut profile, kind, sql, &[], false);
                continue;
            }
            let request = QueryRequest {
                sql: sql.clone(),
                row_limit: 1,
            };
            validate_query_request(&request, self.access_mode)?;
            let page = self
                .execute_query_with_connection_id(input.database, &request, 1, capture_slot)
                .await?;
            let row = page.rows.first().map(Vec::as_slice).unwrap_or_default();
            if kind == DataQualityMetricKind::NullPercent {
                // The sample never reads more than MAX_PROFILE_SAMPLE_ROWS, so
                // this is always representable; saturate defensively if a
                // server returns a malformed count.
                profile.sampled_rows =
                    u32::try_from(row.first().and_then(cell_u64).unwrap_or(0)).unwrap_or(u32::MAX);
                profile.exact = sample_is_exact(u64::from(profile.sampled_rows));
            }
            apply_metric(&mut profile, kind, sql, row, available);
        }
        if cancelled.load(Ordering::Relaxed) {
            profile.cancelled = true;
        }
        Ok(profile)
    }

    /// Counts orphan rows per cached foreign-key relation over the same bounded
    /// filtered sample. Call only from an explicit user action on a worker.
    /// Ineligible (composite, ambiguous, or cross-schema) keys are skipped.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for invalid context or a failed policy
    /// gate or orphan query.
    pub async fn profile_orphan_foreign_keys(
        &self,
        input: DataQualityInput<'_>,
        relations: &[ForeignKeyDescription],
        cancelled: &AtomicBool,
        capture_slot: Option<&std::sync::Arc<std::sync::Mutex<Option<u64>>>>,
    ) -> Result<Vec<OrphanForeignKeyCount>, ConnectorError> {
        validate_input(&input)?;
        let mut counts = Vec::new();
        for key in relations {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            if !eligible_foreign_key(key) {
                continue;
            }
            let sql = orphan_fk_sql(&input, key)?;
            let request = QueryRequest {
                sql: sql.clone(),
                row_limit: 1,
            };
            validate_query_request(&request, self.access_mode)?;
            let page = self
                .execute_query_with_connection_id(input.database, &request, 1, capture_slot)
                .await?;
            let row = page.rows.first().map(Vec::as_slice).unwrap_or_default();
            let sampled_rows = bounded_count(row.get(1).and_then(cell_u64).unwrap_or(0));
            counts.push(OrphanForeignKeyCount {
                column: bounded_text(key.column.clone()).0,
                referenced_table: bounded_text(key.referenced_table.clone()).0,
                referenced_column: bounded_text(key.referenced_column.clone()).0,
                orphans: bounded_count(row.first().and_then(cell_u64).unwrap_or(0)),
                exact: sample_is_exact(u64::from(sampled_rows)),
                sampled_rows,
                sql,
            });
        }
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_domain::FilterOperator;

    fn columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".into(),
                data_type: "bigint".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "email".into(),
                data_type: "varchar(255)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "name".into(),
                data_type: "varchar(128)".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "customer_id".into(),
                data_type: "bigint".into(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    fn input<'a>(
        column: &'a str,
        filters: &'a [TableFilter],
        columns: &'a [ColumnDescription],
    ) -> DataQualityInput<'a> {
        DataQualityInput {
            database: "tenant_a",
            table: "events",
            column,
            columns,
            filters,
            has_primary_key: true,
        }
    }

    #[test]
    fn exact_is_reported_only_below_the_sample_cap() {
        assert!(sample_is_exact(0));
        assert!(sample_is_exact(MAX_PROFILE_SAMPLE_ROWS - 1));
        assert!(!sample_is_exact(MAX_PROFILE_SAMPLE_ROWS));
        assert!(!sample_is_exact(MAX_PROFILE_SAMPLE_ROWS + 1));
    }

    #[test]
    fn every_metric_sql_is_bounded_read_only_and_copyable() {
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let context = input("email", &filters, &cols);
        let sample = sample_select_sql(&context).unwrap();
        assert!(sample.starts_with("SELECT "));
        assert!(sample.contains(&format!("LIMIT {MAX_PROFILE_SAMPLE_ROWS}")));
        assert!(sample.contains("`tenant_a`.`events`"));
        assert!(!sample.contains(';'));
        assert!(query_is_read_only(&sample));

        for kind in DataQualityMetricKind::all() {
            let sql = metric_sql(&context, kind).unwrap();
            assert!(sql.starts_with("SELECT "), "{}", kind.id());
            assert!(sql.contains("dq_sample"), "{}", kind.id());
            if kind == DataQualityMetricKind::DuplicateKey {
                // The duplicate-key check uses its own key-projecting sample.
                assert!(sql.contains(&duplicate_key_sample_sql(&context).unwrap()));
            } else {
                assert!(sql.contains(&sample), "{}", kind.id());
            }
            assert!(sql.len() <= MAX_PROFILE_SQL_CHARS, "{}", kind.id());
            assert!(query_is_read_only(&sql), "{}", kind.id());
            assert!(!sql.contains(';'), "{}", kind.id());
            assert!(!sql.contains("INSERT"), "{}", kind.id());
            assert!(!sql.contains("UPDATE"), "{}", kind.id());
        }
    }

    #[test]
    fn filters_are_inlined_over_the_sample_and_still_copyable() {
        let filters = vec![TableFilter {
            column: "name".into(),
            operator: FilterOperator::Equal,
            value: Some("O'Reilly; DROP TABLE x".into()),
            second_value: None,
        }];
        let cols = columns();
        let context = input("email", &filters, &cols);
        let sql = metric_sql(&context, DataQualityMetricKind::DistinctCount).unwrap();
        assert!(sql.contains("WHERE `name` = 'O''Reilly; DROP TABLE x'"));
        assert!(query_is_read_only(&sql));
        assert!(!sql.contains('?'));
    }

    #[test]
    fn backslash_filter_values_cannot_escape_the_generated_literal() {
        let filters = vec![TableFilter {
            column: "name".into(),
            operator: FilterOperator::Equal,
            value: Some("x\\".into()),
            second_value: None,
        }];
        let cols = columns();
        let context = input("email", &filters, &cols);
        let sql = sample_select_sql(&context).unwrap();
        assert!(sql.contains(r"'x\\'"), "backslash must be escaped: {sql}");
        assert!(query_is_read_only(&sql));
    }

    #[test]
    fn invalid_context_is_rejected_before_sql() {
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let context = input("missing", &filters, &cols);
        assert_eq!(
            sample_select_sql(&context),
            Err(ConnectorError::InvalidIdentifier { kind: "column" })
        );
        let bad_database = DataQualityInput {
            database: "bad name",
            ..context
        };
        assert!(sample_select_sql(&bad_database).is_err());
        let unknown_filter = vec![TableFilter {
            column: "nope".into(),
            operator: FilterOperator::IsNull,
            value: None,
            second_value: None,
        }];
        let context = input("email", &unknown_filter, &cols);
        assert_eq!(
            sample_select_sql(&context),
            Err(ConnectorError::InvalidIdentifier { kind: "column" })
        );
    }

    #[test]
    fn oversized_filter_sql_is_rejected() {
        let filters = vec![TableFilter {
            column: "name".into(),
            operator: FilterOperator::Equal,
            value: Some("x".repeat(MAX_PROFILE_SQL_CHARS)),
            second_value: None,
        }];
        let cols = columns();
        let context = input("email", &filters, &cols);
        assert_eq!(
            sample_select_sql(&context),
            Err(ConnectorError::InvalidQuery)
        );
    }

    #[test]
    fn duplicate_key_sql_projects_every_group_by_column() {
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let context = input("email", &filters, &cols);
        let sql = metric_sql(&context, DataQualityMetricKind::DuplicateKey).unwrap();
        assert!(sql.contains("GROUP BY"));
        assert!(sql.contains("HAVING COUNT(*) > 1"));

        // The derived sample must expose every column the GROUP BY references,
        // otherwise MySQL rejects the statement with error 1054. Extract both
        // lists from the generated SQL so this asserts the real statement shape.
        let group_by = sql
            .split("GROUP BY ")
            .nth(1)
            .expect("GROUP BY present")
            .split(" HAVING")
            .next()
            .expect("GROUP BY list terminated by HAVING");
        let derived = sql
            .split("SELECT 1 FROM (")
            .nth(1)
            .expect("derived sample present")
            .split(") AS dq_sample")
            .next()
            .expect("derived sample aliased as dq_sample");
        for column in &cols {
            let quoted = quote_identifier(&column.name);
            assert!(group_by.contains(&quoted), "GROUP BY missing {quoted}");
            assert!(derived.contains(&quoted), "derived sample missing {quoted}");
        }
        assert!(derived.contains(&format!("LIMIT {MAX_PROFILE_SAMPLE_ROWS}")));
        assert!(derived.contains("`email` AS dq_value"));

        // Availability is an engine decision, not a statement-generation one.
        let mut with_pk = context;
        with_pk.has_primary_key = true;
        assert!(metric_sql(&with_pk, DataQualityMetricKind::DuplicateKey).is_ok());
    }

    #[test]
    fn unavailable_metrics_are_kept_but_never_executed() {
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let mut keyless = input("email", &filters, &cols);
        keyless.has_primary_key = false;
        assert_eq!(
            metrics_to_execute(&keyless),
            DataQualityMetricKind::all().to_vec()
        );

        let mut with_pk = input("email", &filters, &cols);
        with_pk.has_primary_key = true;
        let executable = metrics_to_execute(&with_pk);
        assert_eq!(executable.len(), MAX_PROFILE_METRICS - 1);
        assert!(!executable.contains(&DataQualityMetricKind::DuplicateKey));

        // The skipped metric still produces a result line with copyable SQL
        // and an empty value, so the UI can explain why it does not apply.
        let dupe_sql = metric_sql(&with_pk, DataQualityMetricKind::DuplicateKey).unwrap();
        let mut profile = ColumnDataQualityProfile::default();
        apply_metric(
            &mut profile,
            DataQualityMetricKind::DuplicateKey,
            dupe_sql.clone(),
            &[],
            false,
        );
        let kept = profile.metrics.last().expect("skipped metric kept");
        assert_eq!(kept.kind, DataQualityMetricKind::DuplicateKey);
        assert!(!kept.available);
        assert!(kept.value.is_empty());
        assert_eq!(kept.sql, dupe_sql);
    }

    #[test]
    fn duplicate_key_sql_rejects_an_empty_key_list() {
        let filters: Vec<TableFilter> = Vec::new();
        let no_columns: Vec<ColumnDescription> = Vec::new();
        let context = input("email", &filters, &no_columns);
        assert_eq!(
            duplicate_key_sample_sql(&context),
            Err(ConnectorError::InvalidQuery)
        );
    }

    #[test]
    fn metric_values_are_bounded_and_null_safe() {
        let long = TableCellValue::Text {
            value: "z".repeat(MAX_PROFILE_TEXT_CHARS + 50),
            truncated: true,
        };
        let (value, truncated) = metric_value(DataQualityMetricKind::Minimum, &[long]);
        assert_eq!(value.chars().count(), MAX_PROFILE_TEXT_CHARS);
        assert!(truncated);
        assert_eq!(
            metric_value(DataQualityMetricKind::NullPercent, &[]).0,
            "0.00%"
        );
        assert_eq!(
            metric_value(
                DataQualityMetricKind::NullPercent,
                &[
                    TableCellValue::UnsignedInteger(10),
                    TableCellValue::UnsignedInteger(2)
                ]
            )
            .0,
            "20.00%"
        );
        assert_eq!(
            metric_value(
                DataQualityMetricKind::DistinctCount,
                &[TableCellValue::UnsignedInteger(7)]
            )
            .0,
            "7"
        );
    }

    #[test]
    fn profile_result_never_exceeds_the_metric_cap() {
        let mut profile = ColumnDataQualityProfile::default();
        for kind in DataQualityMetricKind::all() {
            apply_metric(&mut profile, kind, "SELECT 1".into(), &[], true);
        }
        apply_metric(
            &mut profile,
            DataQualityMetricKind::NullPercent,
            "SELECT 1".into(),
            &[],
            true,
        );
        assert_eq!(profile.metrics.len(), MAX_PROFILE_METRICS);
        assert!(profile.truncated);
        assert!(profile.metrics.iter().all(|metric| metric.available));
        assert!(profile
            .metrics
            .iter()
            .all(|metric| metric.sql.starts_with("SELECT ")));
    }

    fn fk(column: &str, table: &str, referenced_column: &str) -> ForeignKeyDescription {
        ForeignKeyDescription {
            column: column.into(),
            referenced_table: table.into(),
            referenced_column: referenced_column.into(),
        }
    }

    #[test]
    fn orphan_sql_is_bounded_read_only_and_copyable() {
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let context = input("email", &filters, &cols);
        let key = fk("customer_id", "customers", "id");
        let sql = orphan_fk_sql(&context, &key).unwrap();
        assert!(sql.starts_with("SELECT COUNT(*) AS dq_orphans"));
        assert!(sql.contains(&format!("LIMIT {MAX_PROFILE_SAMPLE_ROWS}")));
        assert!(sql.contains("LEFT JOIN `tenant_a`.`customers` AS parent"));
        assert!(sql.contains("parent.`id` = child.dq_value"));
        assert!(sql.contains("child.dq_value IS NOT NULL"));
        assert!(sql.contains("parent.`id` IS NULL"));
        assert!(query_is_read_only(&sql));
        assert!(!sql.contains(';'));
        assert!(sql.len() <= MAX_PROFILE_SQL_CHARS);
    }

    #[test]
    fn orphan_exactness_uses_the_same_sample_cap() {
        let below = sample_is_exact(MAX_PROFILE_SAMPLE_ROWS - 1);
        let at_cap = sample_is_exact(MAX_PROFILE_SAMPLE_ROWS);
        assert!(below);
        assert!(!at_cap);
        let count = OrphanForeignKeyCount {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
            orphans: 2,
            exact: below,
            sampled_rows: u32::try_from(MAX_PROFILE_SAMPLE_ROWS - 1).unwrap(),
            sql: "SELECT 1".into(),
        };
        assert!(count.exact);
        assert_eq!(bounded_count(u64::MAX), u32::MAX);
    }

    #[test]
    fn ineligible_foreign_keys_are_skipped() {
        assert!(eligible_foreign_key(&fk("customer_id", "customers", "id")));
        assert!(!eligible_foreign_key(&fk(
            "customer_id",
            "other.customers",
            "id"
        )));
        assert!(!eligible_foreign_key(&fk("", "customers", "id")));
        assert!(!eligible_foreign_key(&fk("customer_id", "", "id")));
        assert!(!eligible_foreign_key(&fk("customer_id", "customers", "")));
        let filters: Vec<TableFilter> = Vec::new();
        let cols = columns();
        let context = input("email", &filters, &cols);
        assert_eq!(
            orphan_fk_sql(&context, &fk("customer_id", "other.customers", "id")),
            Err(ConnectorError::InvalidIdentifier {
                kind: "foreign key"
            })
        );
    }
}
