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
    use my_dbms_connectors::cross_tenant_compare::collect_bounded_pages;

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
}
