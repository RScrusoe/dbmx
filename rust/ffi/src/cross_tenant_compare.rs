//! Rust-only engine entry points for explicit cross-database comparison.
//!
//! Records here are plain Rust types, not `UniFFI` exports: the Swift ABI is
//! unchanged. The engine never starts a comparison on its own, writes no
//! result to `SQLite`, and exposes no statement that could synchronize data.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub use my_dbms_connectors::cross_tenant_compare::{
    analyze_rows, analyze_structure, clamp_compare_page_size, compare_page_sql,
    BoundedPageCollection, ComparedColumnRow, ComparedRow, ComparedRowSample, DatabaseComparison,
    RowComparison, RowDifferenceCounts, RowDifferenceKind, StructureComparison,
    StructureDifference, StructureDifferenceKind, COMPARE_STRUCTURE_SQL, DEFAULT_COMPARE_PAGE_SIZE,
    MAX_COMPARE_FINDINGS, MAX_COMPARE_PAGES, MAX_COMPARE_ROWS_PER_SIDE, MAX_COMPARE_SAMPLES,
};

use crate::{map_connector_error, ExplorerEngine, ExplorerError};

/// Cooperative cancellation shared between the UI thread and a comparison
/// worker. Checked between bounded pages by the connector engine.
#[derive(Clone, Default)]
pub struct CompareCancellation {
    flag: Arc<AtomicBool>,
}

impl CompareCancellation {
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

impl ExplorerEngine {
    /// Compares structure of two databases on a single profile. Both names are
    /// resolved through the same profile explorer, so a cross-profile compare
    /// is structurally impossible.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, databases that
    /// cannot be reached, or a failed metadata read.
    pub fn compare_structure(
        &self,
        profile_id: impl AsRef<str>,
        left_database: impl AsRef<str>,
        right_database: impl AsRef<str>,
    ) -> Result<StructureComparison, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let left_database = left_database.as_ref();
        let right_database = right_database.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        self.runtime.block_on(async {
            explorer
                .compare_structure(left_database, right_database)
                .await
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Compares bounded rows of one table between two databases on one profile.
    /// Call only from an explicit user action, on a worker thread.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, databases that
    /// cannot be reached, or a failed metadata or page read.
    pub fn compare_table_rows(
        &self,
        profile_id: impl AsRef<str>,
        left_database: impl AsRef<str>,
        right_database: impl AsRef<str>,
        table: impl AsRef<str>,
        page_size: u32,
        cancellation: &CompareCancellation,
    ) -> Result<RowComparison, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let left_database = left_database.as_ref();
        let right_database = right_database.as_ref();
        let table = table.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        self.runtime.block_on(async {
            explorer
                .compare_table_rows(
                    left_database,
                    right_database,
                    table,
                    page_size,
                    &cancellation.flag,
                )
                .await
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Runs both explicit comparisons under one cancellation token.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile or a failed read.
    pub fn compare_databases(
        &self,
        profile_id: impl AsRef<str>,
        left_database: impl AsRef<str>,
        right_database: impl AsRef<str>,
        table: Option<String>,
        page_size: u32,
        cancellation: &CompareCancellation,
    ) -> Result<DatabaseComparison, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let left_database = left_database.as_ref();
        let right_database = right_database.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        self.runtime.block_on(async {
            let structure = explorer
                .compare_structure(left_database, right_database)
                .await
                .map_err(|error| map_connector_error(&error))?;
            let rows = match table {
                Some(table) => Some(
                    explorer
                        .compare_table_rows(
                            left_database,
                            right_database,
                            &table,
                            page_size,
                            &cancellation.flag,
                        )
                        .await
                        .map_err(|error| map_connector_error(&error))?,
                ),
                None => None,
            };
            Ok(DatabaseComparison { structure, rows })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ConnectionProfileInput, ExplorerEngine, ProfileAccessMode, ProfileEngine, ProfileTlsMode,
    };
    use my_dbms_connectors::cross_tenant_compare::collect_bounded_pages;

    const EXTRA_DATABASE: &str = "mydbms_it_extra";

    #[test]
    fn cancellation_is_shared_and_sticky() {
        let token = CompareCancellation::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        clone.cancel();
        assert!(token.is_cancelled());
        assert!(clone.is_cancelled());
    }

    #[test]
    fn rust_only_boundary_never_generates_sync_sql() {
        let sql = compare_page_sql("events", &["id".into()], 100, 0).unwrap();
        assert!(sql.starts_with("SELECT "));
        assert!(!sql.contains("INSERT"));
        assert!(!sql.contains("UPDATE"));
        assert!(COMPARE_STRUCTURE_SQL.starts_with("SELECT "));
    }

    fn d1_engine() -> (tempfile::TempDir, Arc<ExplorerEngine>, String) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(crate::ConnectionProfileInput {
                id: "compare-d1".to_owned(),
                name: "compare".to_owned(),
                host: String::new(),
                port: 0,
                username: String::new(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: crate::ProfileAccessMode::ReadOnly,
                tls_mode: crate::ProfileTlsMode::Disabled,
                default_database: Some("shop1".to_owned()),
                folder: None,
                engine: crate::ProfileEngine::D1,
                d1_account_id: None,
            })
            .expect("D1 profile saves");
        (directory, engine, profile.id)
    }

    #[test]
    fn cancelled_page_collection_short_circuits_before_any_fetch() {
        let cancelled = Arc::new(AtomicBool::new(true));
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&fetches);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");

        let collection = runtime.block_on(collect_bounded_pages::<u32, _, _>(
            MAX_COMPARE_PAGES,
            MAX_COMPARE_ROWS_PER_SIDE,
            &cancelled,
            |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                async { Ok((vec![1_u32], true)) }
            },
        ));

        let collection = collection.expect("cancellation is a bounded result, not an error");
        assert!(collection.cancelled);
        assert!(collection.items.is_empty());
        assert_eq!(fetches.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn fetched_pages_are_bounded_and_report_truncation() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = Arc::clone(&fetches);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");

        let collection = runtime
            .block_on(collect_bounded_pages::<u32, _, _>(
                MAX_COMPARE_PAGES,
                3,
                &cancelled,
                |_page| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    async { Ok((vec![1_u32, 2], true)) }
                },
            ))
            .expect("a non-cancelled page collection is a bounded result");

        assert_eq!(collection.items, vec![1, 2, 1]);
        assert!(collection.truncated);
        assert!(!collection.cancelled);
        assert_eq!(fetches.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn d1_comparison_dispatch_maps_unsupported_and_unknown_profile_stably() {
        let (_directory, engine, profile_id) = d1_engine();
        let cancellation = CompareCancellation::new();
        cancellation.cancel();
        assert!(cancellation.is_cancelled());

        assert!(matches!(
            engine.compare_structure(&profile_id, "shop1", "other"),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.compare_table_rows(&profile_id, "shop1", "other", "events", 25, &cancellation),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.compare_databases(
                &profile_id,
                "shop1",
                "other",
                Some("events".to_owned()),
                25,
                &cancellation,
            ),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.compare_databases(&profile_id, "shop1", "other", None, 25, &cancellation),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.compare_structure("missing", "shop1", "other"),
            Err(ExplorerError::ProfileNotFound)
        ));
    }

    #[test]
    fn comparison_connector_errors_map_to_stable_explorer_errors() {
        assert!(matches!(
            map_connector_error(&my_dbms_connectors::ConnectorError::UnsupportedOperation {
                operation: "cross-database row comparison",
            }),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            map_connector_error(&my_dbms_connectors::ConnectorError::OperationTimedOut {
                operation: "compare structure metadata",
            }),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            map_connector_error(&my_dbms_connectors::ConnectorError::ConnectionFailed {
                operation: "d1 spawn",
            }),
            ExplorerError::Connection
        ));
        assert!(matches!(
            map_connector_error(&my_dbms_connectors::ConnectorError::DatabaseOperation {
                operation: "compare structure metadata",
            }),
            ExplorerError::Explorer
        ));
    }

    fn live_engine() -> (tempfile::TempDir, Arc<ExplorerEngine>, String, String) {
        let env = |name: &str| {
            std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set by the IT harness"))
        };
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let database = env("MYSQL_TEST_DATABASE");
        let profile = engine
            .save_profile(ConnectionProfileInput {
                id: "compare-live".to_owned(),
                name: "IT compare".to_owned(),
                host: env("MYSQL_TEST_HOST"),
                port: env("MYSQL_TEST_PORT").parse().expect("port parses"),
                username: env("MYSQL_TEST_USERNAME"),
                password: env("MYSQL_TEST_PASSWORD"),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Disabled,
                default_database: Some(database.clone()),
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("live MySQL profile saves");
        (directory, engine, profile.id, database)
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn live_structure_comparison_reports_each_databases_only_tables() {
        let (_directory, engine, profile_id, database) = live_engine();

        let structure = engine
            .compare_structure(&profile_id, &database, EXTRA_DATABASE)
            .expect("both live databases can be read");

        assert!(structure.tables_left > structure.tables_right);
        assert_eq!(structure.tables_right, 1);
        assert_eq!(structure.tables_common, 0);
        assert!(structure
            .differences
            .iter()
            .any(
                |difference| difference.kind == StructureDifferenceKind::TableOnlyInLeft
                    && difference.table == "no_pk"
            ));
        assert!(structure
            .differences
            .iter()
            .any(
                |difference| difference.kind == StructureDifferenceKind::TableOnlyInRight
                    && difference.table == "lonely"
            ));
        assert!(!structure.cancelled);
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn live_row_comparison_of_the_same_table_has_no_differences() {
        let (_directory, engine, profile_id, database) = live_engine();
        let cancellation = CompareCancellation::new();

        let rows = engine
            .compare_table_rows(
                &profile_id,
                &database,
                &database,
                "created_ts",
                25,
                &cancellation,
            )
            .expect("both sides of the same table can be read");

        assert_eq!(rows.table, "created_ts");
        assert_eq!(rows.left_rows, 3);
        assert_eq!(rows.right_rows, 3);
        assert_eq!((rows.added, rows.missing, rows.changed), (0, 0, 0));
        assert!(!rows.key_fallback_used);
        assert!(!rows.counts_only);
        assert!(!rows.cancelled);
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn live_combined_comparison_without_a_table_skips_the_row_read() {
        let (_directory, engine, profile_id, database) = live_engine();
        let cancellation = CompareCancellation::new();

        let comparison = engine
            .compare_databases(&profile_id, &database, &database, None, 25, &cancellation)
            .expect("combined structure comparison succeeds");

        assert!(comparison.rows.is_none());
        assert!(comparison.structure.differences.is_empty());
        assert!(comparison.structure.tables_common >= 3);
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn live_combined_comparison_with_a_table_reports_bounded_rows() {
        let (_directory, engine, profile_id, database) = live_engine();
        let cancellation = CompareCancellation::new();

        let comparison = engine
            .compare_databases(
                &profile_id,
                &database,
                &database,
                Some("created_ts".to_owned()),
                25,
                &cancellation,
            )
            .expect("combined structure and row comparison succeeds");

        let rows = comparison.rows.expect("the requested table comparison");
        assert_eq!(rows.table, "created_ts");
        assert_eq!((rows.left_rows, rows.right_rows), (3, 3));
        assert_eq!((rows.added, rows.missing, rows.changed), (0, 0, 0));
        assert!(comparison.structure.differences.is_empty());
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn live_combined_comparison_maps_a_failed_row_read_to_the_stable_error() {
        let (_directory, engine, profile_id, database) = live_engine();
        let cancellation = CompareCancellation::new();

        let error = engine
            .compare_databases(
                &profile_id,
                &database,
                &database,
                Some("no_such_table".to_owned()),
                25,
                &cancellation,
            )
            .expect_err("a missing table fails only after structure succeeds");

        assert!(matches!(error, ExplorerError::Explorer), "{error:?}");
    }
}
