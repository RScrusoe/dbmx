//! Rust-only engine entry point for explicit column data-quality profiling.
//!
//! These are plain Rust records and an `impl ExplorerEngine` block, not `UniFFI`
//! exports: the Swift ABI is unchanged. Results are process-lifetime values
//! owned by the caller and are never written to `SQLite` or to the F-032
//! retained table cache. D1 is explicitly unsupported.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use my_dbms_connectors::ColumnDescription;
use my_dbms_domain::{ConnectionEngine, TableFilter};

pub use my_dbms_connectors::data_quality::{
    metric_sql, sample_is_exact, sample_select_sql, ColumnDataQualityProfile, DataQualityInput,
    DataQualityMetric, DataQualityMetricKind, MAX_PROFILE_KEY_COLUMNS, MAX_PROFILE_METRICS,
    MAX_PROFILE_SAMPLE_ROWS, MAX_PROFILE_SQL_CHARS, MAX_PROFILE_TEXT_CHARS,
};

use crate::{
    map_connector_error, profile_explorer::ProfileExplorer, table_filter_operator, ExplorerEngine,
    ExplorerError, MysqlCancelOutcome, ProfileEngine, ProfileTarget, TableColumnRecord,
    TableFilterInput,
};

/// Cooperative cancellation for one profile worker. The server-side half
/// reuses the existing F-094 run token and `MysqlCancelOutcome` path via
/// [`ExplorerEngine::cancel_data_quality_query`].
#[derive(Clone, Default)]
pub struct DataQualityCancellation {
    flag: Arc<AtomicBool>,
}

impl DataQualityCancellation {
    #[must_use]
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

/// Only `MySQL` has the bounded sampling SQL and `KILL QUERY` path this feature
/// needs. D1 profiles get no palette action and no engine work.
#[must_use]
pub fn engine_supports_profile(engine: ConnectionEngine) -> bool {
    matches!(engine, ConnectionEngine::MySql)
}

/// App-facing form of [`engine_supports_profile`]: lets the palette refuse the
/// action for D1 before any worker or SQL exists.
#[must_use]
pub fn profile_engine_supports(engine: ProfileEngine) -> bool {
    matches!(engine, ProfileEngine::MySql)
}

fn unsupported_error() -> ExplorerError {
    ExplorerError::Explorer
}

fn connector_columns(columns: &[TableColumnRecord]) -> Vec<ColumnDescription> {
    columns
        .iter()
        .map(|column| ColumnDescription {
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            nullable: column.nullable,
            column_key: column.column_key.clone(),
            is_auto_increment: column.is_auto_increment,
        })
        .collect()
}

fn connector_filters(filters: &[TableFilterInput]) -> Vec<TableFilter> {
    filters
        .iter()
        .map(|filter| TableFilter {
            column: filter.column.clone(),
            operator: table_filter_operator(filter.operator),
            value: filter.value.clone(),
            second_value: filter.second_value.clone(),
        })
        .collect()
}

impl ExplorerEngine {
    /// Profiles one column of the current table over at most 100,000 rows of
    /// the current filters. Call only from an explicit user action on a worker
    /// thread. `run_token` is the existing F-094 query-run identity; the guard
    /// registered for it is dropped when this call finishes.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, a D1 profile,
    /// invalid context, a failed policy gate, or a failed metric query.
    // Rust-only Rust API; an options struct would churn all app call sites.
    #[allow(clippy::too_many_arguments)]
    pub fn profile_column_data_quality(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
        table: impl AsRef<str>,
        column: impl AsRef<str>,
        columns: &[TableColumnRecord],
        filters: &[TableFilterInput],
        run_token: u64,
        cancellation: &DataQualityCancellation,
    ) -> Result<ColumnDataQualityProfile, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let table = table.as_ref();
        let column = column.as_ref();
        if matches!(self.profile_target(profile_id)?, ProfileTarget::D1 { .. }) {
            return Err(unsupported_error());
        }
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let mysql = match &explorer {
            ProfileExplorer::MySql(mysql) => mysql,
            ProfileExplorer::D1(_) => return Err(unsupported_error()),
        };
        let columns = connector_columns(columns);
        let filters = connector_filters(filters);
        let has_primary_key = columns
            .iter()
            .any(|column| column.column_key.eq_ignore_ascii_case("PRI"));
        let input = || DataQualityInput {
            database,
            table,
            column,
            columns: &columns,
            filters: &filters,
            has_primary_key,
        };

        if let Some((slot, guard)) = self.register_query_run_connection_id(profile_id, run_token) {
            let result = self
                .runtime
                .block_on(mysql.profile_column_data_quality(
                    input(),
                    &cancellation.flag,
                    Some(&slot),
                ))
                .map_err(|error| map_connector_error(&error));
            drop(guard);
            result
        } else {
            self.runtime
                .block_on(mysql.profile_column_data_quality(input(), &cancellation.flag, None))
                .map_err(|error| map_connector_error(&error))
        }
    }

    /// Server-side cancellation through the existing F-094 run-token path.
    /// The returned outcome is the existing `MysqlCancelOutcome`: the UI hides
    /// the Stop action after `PermissionDenied`.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile or a command that
    /// cannot be issued; an already-finished run reports
    /// `MysqlCancelOutcome::AlreadyFinished`.
    pub fn cancel_data_quality_query(
        &self,
        profile_id: impl AsRef<str>,
        run_token: u64,
    ) -> Result<MysqlCancelOutcome, ExplorerError> {
        self.cancel_mysql_query_for_run(profile_id.as_ref().to_owned(), run_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, key: &str) -> TableColumnRecord {
        TableColumnRecord {
            name: name.into(),
            data_type: "varchar(64)".into(),
            nullable: true,
            column_key: key.into(),
            is_auto_increment: false,
        }
    }

    #[test]
    fn cancellation_token_is_shared_and_sticky() {
        let token = DataQualityCancellation::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        clone.cancel();
        assert!(token.is_cancelled());
        assert!(clone.is_cancelled());
    }

    #[test]
    fn d1_is_unsupported_and_mysql_is_supported() {
        assert!(engine_supports_profile(ConnectionEngine::MySql));
        assert!(!engine_supports_profile(ConnectionEngine::D1));
        assert!(profile_engine_supports(ProfileEngine::MySql));
        assert!(!profile_engine_supports(ProfileEngine::D1));
        assert!(matches!(unsupported_error(), ExplorerError::Explorer));
    }

    #[test]
    fn input_conversion_preserves_columns_filters_and_key_state() {
        let columns = vec![column("id", "PRI"), column("email", "")];
        let converted = connector_columns(&columns);
        assert_eq!(converted[0].name, "id");
        assert_eq!(converted[0].column_key, "PRI");
        assert_eq!(converted[1].name, "email");
        assert!(converted
            .iter()
            .any(|column| column.column_key.eq_ignore_ascii_case("PRI")));

        let filters = vec![TableFilterInput {
            column: "email".into(),
            operator: crate::TableFilterOperator::IsNotNull,
            value: None,
            second_value: None,
        }];
        let converted = connector_filters(&filters);
        assert_eq!(converted.len(), 1);
        assert_eq!(converted[0].column, "email");
        assert_eq!(
            converted[0].operator,
            my_dbms_domain::FilterOperator::IsNotNull
        );
    }

    #[test]
    fn profile_result_has_no_cache_key_or_durable_field() {
        let profile = ColumnDataQualityProfile::default();
        let ColumnDataQualityProfile {
            database,
            table,
            column,
            exact,
            sampled_rows,
            sample_sql,
            metrics,
            cancelled,
            truncated,
        } = profile;
        assert!(database.is_empty() && table.is_empty() && column.is_empty());
        assert!(!exact && sampled_rows == 0 && sample_sql.is_empty());
        assert!(metrics.is_empty() && !cancelled && !truncated);
    }

    #[test]
    fn sql_helpers_cross_the_rust_only_boundary_copyable() {
        let columns = vec![column("email", "")];
        let converted = connector_columns(&columns);
        let filters: Vec<TableFilter> = Vec::new();
        let input = DataQualityInput {
            database: "tenant_a",
            table: "events",
            column: "email",
            columns: &converted,
            filters: &filters,
            has_primary_key: false,
        };
        let sql = metric_sql(&input, DataQualityMetricKind::DistinctCount).unwrap();
        assert!(sql.starts_with("SELECT "));
        assert!(sql.contains("LIMIT 100000"));
        assert!(sample_is_exact(MAX_PROFILE_SAMPLE_ROWS - 1));
        assert!(!sample_is_exact(MAX_PROFILE_SAMPLE_ROWS));
    }
}
