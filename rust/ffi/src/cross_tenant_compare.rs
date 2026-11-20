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
}
