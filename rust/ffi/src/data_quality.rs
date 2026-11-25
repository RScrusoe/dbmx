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
    eligible_foreign_key, metric_sql, orphan_fk_sql, sample_is_exact, sample_select_sql,
    ColumnDataQualityProfile, DataQualityInput, DataQualityMetric, DataQualityMetricKind,
    OrphanForeignKeyCount, MAX_PROFILE_KEY_COLUMNS, MAX_PROFILE_METRICS, MAX_PROFILE_SAMPLE_ROWS,
    MAX_PROFILE_SQL_CHARS, MAX_PROFILE_TEXT_CHARS,
};
pub use my_dbms_connectors::ForeignKeyDescription;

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

    /// Reads the F-085 in-memory foreign-key tier only. Never fetches a catalog
    /// and never writes durable state; returns an empty list when the metadata
    /// has not been cached for this table yet.
    #[must_use]
    pub fn cached_foreign_keys_for_table(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> Vec<ForeignKeyDescription> {
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        let Ok(mut memo) = self.schema_memo.lock() else {
            return Vec::new();
        };
        if self.refresh_schema_memo_epoch(&mut memo).is_err() {
            return Vec::new();
        }
        memo.foreign_keys
            .get(&key)
            .map(|keys| (**keys).clone())
            .unwrap_or_default()
    }

    /// Counts orphans per cached FK relation over the F-108 sample. Call only
    /// from an explicit user action on a worker thread.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, a D1 profile,
    /// invalid context, a failed policy gate, or a failed orphan query.
    // Rust-only Rust API; an options struct would churn all app call sites.
    #[allow(clippy::too_many_arguments)]
    pub fn profile_orphan_foreign_keys(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
        table: impl AsRef<str>,
        column: impl AsRef<str>,
        columns: &[TableColumnRecord],
        filters: &[TableFilterInput],
        relations: &[ForeignKeyDescription],
        run_token: u64,
        cancellation: &DataQualityCancellation,
    ) -> Result<Vec<OrphanForeignKeyCount>, ExplorerError> {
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
                .block_on(mysql.profile_orphan_foreign_keys(
                    input(),
                    relations,
                    &cancellation.flag,
                    Some(&slot),
                ))
                .map_err(|error| map_connector_error(&error));
            drop(guard);
            result
        } else {
            self.runtime
                .block_on(mysql.profile_orphan_foreign_keys(
                    input(),
                    relations,
                    &cancellation.flag,
                    None,
                ))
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
    use crate::{ConnectionProfileInput, ProfileAccessMode, ProfileTlsMode};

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
    fn orphan_result_has_no_cache_key_or_durable_field() {
        let count = OrphanForeignKeyCount {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
            orphans: 1,
            exact: true,
            sampled_rows: 10,
            sql: "SELECT 1".into(),
        };
        let OrphanForeignKeyCount {
            column,
            referenced_table,
            referenced_column,
            orphans,
            exact,
            sampled_rows,
            sql,
        } = count;
        assert_eq!(column, "customer_id");
        assert_eq!(referenced_table, "customers");
        assert_eq!(referenced_column, "id");
        assert_eq!(orphans, 1);
        assert!(exact);
        assert_eq!(sampled_rows, 10);
        assert_eq!(sql, "SELECT 1");
    }

    #[test]
    fn cached_foreign_keys_for_table_reads_only_the_memo() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        assert!(engine
            .cached_foreign_keys_for_table("profile-a", "tenant_a", "events")
            .is_empty());
        assert!(!engine_supports_profile(ConnectionEngine::D1));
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

    #[test]
    fn every_metric_kind_has_a_stable_id_and_label() {
        let expected = [
            (DataQualityMetricKind::NullPercent, "nullPercent", "NULL %"),
            (
                DataQualityMetricKind::DistinctCount,
                "distinctCount",
                "Distinct values",
            ),
            (DataQualityMetricKind::Minimum, "minimum", "Minimum"),
            (DataQualityMetricKind::Maximum, "maximum", "Maximum"),
            (
                DataQualityMetricKind::Duplicates,
                "duplicates",
                "Duplicate rows",
            ),
            (
                DataQualityMetricKind::DuplicateKey,
                "duplicateKey",
                "Duplicate key candidates",
            ),
        ];
        let kinds: Vec<_> = expected.iter().map(|(kind, _, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec![
                DataQualityMetricKind::NullPercent,
                DataQualityMetricKind::DistinctCount,
                DataQualityMetricKind::Minimum,
                DataQualityMetricKind::Maximum,
                DataQualityMetricKind::Duplicates,
                DataQualityMetricKind::DuplicateKey,
            ]
        );
        for (kind, id, label) in expected {
            assert_eq!(kind.id(), id);
            assert_eq!(kind.label(), label);
        }
    }

    #[test]
    fn metric_values_decode_every_cell_shape_and_saturate_counts() {
        use my_dbms_connectors::{
            data_quality::metric_value as connector_metric_value, TableCellValue,
        };

        let text = |value: &str| TableCellValue::Text {
            value: value.to_owned(),
            truncated: false,
        };

        assert_eq!(
            connector_metric_value(DataQualityMetricKind::NullPercent, &[text("10"), text("3")]),
            ("30.00%".to_owned(), false)
        );
        assert_eq!(
            connector_metric_value(
                DataQualityMetricKind::NullPercent,
                &[TableCellValue::Null, TableCellValue::Null]
            ),
            ("0.00%".to_owned(), false)
        );
        assert_eq!(
            connector_metric_value(
                DataQualityMetricKind::NullPercent,
                &[text("4294967296"), text("4294967295")]
            ),
            ("100.00%".to_owned(), false),
            "counts above u32::MAX saturate instead of wrapping"
        );
        assert_eq!(
            connector_metric_value(
                DataQualityMetricKind::Duplicates,
                &[TableCellValue::SignedInteger(-1)]
            ),
            ("0".to_owned(), false)
        );
        assert_eq!(
            connector_metric_value(
                DataQualityMetricKind::DistinctCount,
                &[
                    TableCellValue::Null,
                    TableCellValue::Bytes {
                        value: vec![1, 2],
                        truncated: false
                    }
                ]
            ),
            ("0".to_owned(), false)
        );
        assert_eq!(
            connector_metric_value(
                DataQualityMetricKind::DuplicateKey,
                &[TableCellValue::Decimal(" 12 ".to_owned())]
            ),
            ("12".to_owned(), false)
        );

        for kind in [
            DataQualityMetricKind::Minimum,
            DataQualityMetricKind::Maximum,
        ] {
            assert_eq!(connector_metric_value(kind, &[]), (String::new(), false));
            assert_eq!(
                connector_metric_value(kind, &[TableCellValue::Null]),
                (String::new(), false)
            );
            assert_eq!(
                connector_metric_value(kind, &[TableCellValue::Boolean(true)]).0,
                "true"
            );
            assert_eq!(
                connector_metric_value(kind, &[TableCellValue::FloatingPoint(1.5)]).0,
                "1.5"
            );
            assert_eq!(
                connector_metric_value(kind, &[TableCellValue::Time("12:30:00".into())]).0,
                "12:30:00"
            );
            assert_eq!(
                connector_metric_value(
                    kind,
                    &[TableCellValue::Json {
                        value: "{\"a\":1}".into(),
                        truncated: false
                    }]
                )
                .0,
                "{\"a\":1}"
            );
        }

        let long = TableCellValue::Date("d".repeat(MAX_PROFILE_TEXT_CHARS + 20));
        assert_eq!(
            connector_metric_value(DataQualityMetricKind::Maximum, &[long]),
            ("d".repeat(MAX_PROFILE_TEXT_CHARS), true)
        );
    }

    #[test]
    fn filters_of_every_operator_map_to_domain_operators() {
        use crate::TableFilterOperator;

        let pairs = [
            (
                TableFilterOperator::Equal,
                my_dbms_domain::FilterOperator::Equal,
            ),
            (
                TableFilterOperator::Between,
                my_dbms_domain::FilterOperator::Between,
            ),
            (
                TableFilterOperator::JsonContains,
                my_dbms_domain::FilterOperator::JsonContains,
            ),
            (
                TableFilterOperator::IsNull,
                my_dbms_domain::FilterOperator::IsNull,
            ),
            (
                TableFilterOperator::IsNotNull,
                my_dbms_domain::FilterOperator::IsNotNull,
            ),
        ];
        let inputs: Vec<_> = pairs
            .iter()
            .map(|(operator, _)| TableFilterInput {
                column: "email".into(),
                operator: *operator,
                value: None,
                second_value: None,
            })
            .collect();
        let converted = connector_filters(&inputs);
        assert_eq!(converted.len(), pairs.len());
        for (converted, (_, expected)) in converted.iter().zip(pairs.iter()) {
            assert_eq!(converted.column, "email");
            assert_eq!(converted.operator, *expected);
        }
    }

    fn engine_with_d1_profile() -> (tempfile::TempDir, Arc<ExplorerEngine>, String) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let d1 = engine
            .save_profile(ConnectionProfileInput {
                id: "dq-d1".to_owned(),
                name: "D1 data quality".to_owned(),
                host: String::new(),
                port: 0,
                username: String::new(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadWrite,
                tls_mode: ProfileTlsMode::Disabled,
                default_database: Some("shop1-prod".to_owned()),
                folder: None,
                engine: ProfileEngine::D1,
                d1_account_id: Some("acct-123".to_owned()),
            })
            .expect("D1 profile should save");
        (directory, engine, d1.id)
    }

    fn engine_with_mysql_profile() -> (tempfile::TempDir, Arc<ExplorerEngine>, String) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine
            .save_profile(ConnectionProfileInput {
                id: "dq-mysql".to_owned(),
                name: "MySQL data quality".to_owned(),
                host: "db.example.test".to_owned(),
                port: 3306,
                username: "reader".to_owned(),
                password: "not-a-real-secret".to_owned(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Disabled,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("MySQL profile should save");
        (directory, engine, mysql.id)
    }

    #[test]
    fn d1_profiles_are_rejected_before_any_profile_query() {
        let (_directory, engine, id) = engine_with_d1_profile();
        let cancellation = DataQualityCancellation::default();
        assert!(!cancellation.is_cancelled());

        assert!(matches!(
            engine.profile_column_data_quality(
                &id,
                "tenant_a",
                "events",
                "email",
                &[],
                &[],
                1,
                &cancellation,
            ),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.profile_orphan_foreign_keys(
                &id,
                "tenant_a",
                "events",
                "email",
                &[],
                &[],
                &[],
                1,
                &cancellation,
            ),
            Err(ExplorerError::Explorer)
        ));
    }

    #[test]
    fn cancel_dispatch_maps_unknown_d1_and_finished_runs() {
        let (_d1_dir, d1_engine, d1_id) = engine_with_d1_profile();
        assert!(matches!(
            d1_engine.cancel_data_quality_query(&d1_id, 1),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            d1_engine.cancel_data_quality_query("missing-profile", 1),
            Err(ExplorerError::ProfileNotFound)
        ));

        let (_mysql_dir, mysql_engine, mysql_id) = engine_with_mysql_profile();
        assert_eq!(
            mysql_engine
                .cancel_data_quality_query(&mysql_id, 1)
                .expect("no in-flight run has nothing to kill"),
            MysqlCancelOutcome::AlreadyFinished
        );
    }
}
