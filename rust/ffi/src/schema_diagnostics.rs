//! Rust-only engine entry point for the explicit schema diagnostics scan.
//!
//! The records cross the generated boundary so the Rune app can render them,
//! but the scan itself is never started by the engine: there is no background
//! hook, no durable cache, and no path that executes a suggested fix.

use my_dbms_connectors::schema_diagnostics::SchemaFindingSeverity as ConnectorSeverity;

use crate::{map_connector_error, ExplorerEngine, ExplorerError};

/// Plain-language priority of one finding, ordered for UI grouping.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum SchemaFindingSeverity {
    Warning,
    Notice,
}

/// One read-only finding with optional copy-only fix text.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct SchemaFindingRecord {
    pub check_id: String,
    pub severity: SchemaFindingSeverity,
    pub object_name: String,
    pub explanation: String,
    pub suggested_sql: Option<String>,
}

/// Bounded result of one explicit scan of the current database.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct SchemaScanRecord {
    pub findings: Vec<SchemaFindingRecord>,
    pub tables_examined: u32,
    pub rows_examined: u32,
    pub truncated: bool,
}

impl ExplorerEngine {
    /// Runs one bounded metadata query for the profile's current database.
    ///
    /// Call this only from an explicit user action, on a worker thread. No
    /// result is stored in `SQLite` and no suggestion is executed by the engine.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, an unsupported
    /// engine, or a failed or timed-out metadata query.
    pub fn scan_schema(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
    ) -> Result<SchemaScanRecord, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let scan = self.runtime.block_on(async {
            explorer
                .scan_schema(database)
                .await
                .map_err(|error| map_connector_error(&error))
        })?;
        Ok(scan_record(scan))
    }
}

/// Converts a connector scan into one bounded FFI transfer.
#[must_use]
pub(crate) fn scan_record(
    scan: my_dbms_connectors::schema_diagnostics::SchemaScan,
) -> SchemaScanRecord {
    SchemaScanRecord {
        findings: scan
            .findings
            .into_iter()
            .map(|finding| SchemaFindingRecord {
                check_id: finding.check_id.to_owned(),
                severity: match finding.severity {
                    ConnectorSeverity::Warning => SchemaFindingSeverity::Warning,
                    ConnectorSeverity::Notice => SchemaFindingSeverity::Notice,
                },
                object_name: finding.object_name,
                explanation: finding.explanation,
                suggested_sql: finding.suggested_sql,
            })
            .collect(),
        tables_examined: u32::try_from(scan.tables_examined).unwrap_or(u32::MAX),
        rows_examined: u32::try_from(scan.rows_examined).unwrap_or(u32::MAX),
        truncated: scan.truncated,
    }
}

/// Test seam: analyzes synthetic metadata without a connection.
#[cfg(test)]
pub(crate) fn scan_from_rows(
    rows: &[my_dbms_connectors::schema_diagnostics::SchemaMetadataRow],
) -> SchemaScanRecord {
    scan_record(my_dbms_connectors::schema_diagnostics::analyze_schema_metadata(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_connectors::schema_diagnostics::SchemaMetadataRow;

    fn row(table: &str, index: Option<&str>, seq: Option<&str>) -> SchemaMetadataRow {
        SchemaMetadataRow {
            table_name: Some(table.into()),
            index_name: index.map(str::to_owned),
            column_name: Some("id".into()),
            seq_in_index: seq.map(str::to_owned),
            non_unique: Some("1".into()),
            sub_part: None,
            index_type: Some("BTREE".into()),
            table_collation: Some("utf8mb4_0900_ai_ci".into()),
            schema_collation: Some("utf8mb4_0900_ai_ci".into()),
            table_engine: Some("InnoDB".into()),
        }
    }

    #[test]
    fn empty_metadata_never_starts_a_finding() {
        let scan = scan_from_rows(&[]);
        assert!(scan.findings.is_empty());
        assert_eq!(scan.tables_examined, 0);
        assert!(!scan.truncated);
    }

    #[test]
    fn malformed_and_unbounded_metadata_stay_bounded_at_the_boundary() {
        let mut rows = vec![SchemaMetadataRow::default(), row("", None, None)];
        for table in 0..250 {
            rows.push(row(&format!("t{table}"), None, None));
        }
        let scan = scan_from_rows(&rows);
        assert_eq!(
            scan.findings.len(),
            my_dbms_connectors::schema_diagnostics::MAX_SCHEMA_FINDINGS
        );
        assert!(scan.truncated);
        assert_eq!(scan.findings[0].severity, SchemaFindingSeverity::Warning);
        assert!(scan.findings[0]
            .suggested_sql
            .as_deref()
            .is_some_and(|sql| sql.starts_with("ALTER TABLE")));
    }
}
