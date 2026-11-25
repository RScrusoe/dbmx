//! Rust-only engine entry point for the explicit schema diagnostics scan.
//!
//! The records cross the generated boundary so the Rune app can render them,
//! but the scan itself is never started by the engine: there is no background
//! hook, no durable cache, and no path that executes a suggested fix.

use std::sync::atomic::AtomicBool;

use my_dbms_connectors::{
    schema_diagnostics::SchemaFindingSeverity as ConnectorSeverity, ConnectorError,
};

use crate::{
    map_connector_error, profile_explorer::ProfileExplorer, ExplorerEngine, ExplorerError,
};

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

    /// Same bounded scan, with a Rust-only cancellation flag checked before the
    /// metadata query, between bounded row batches, and between tables. The
    /// app should pass the flag it already flips on context/tab switch.
    /// Cancellation yields a bounded partial record (`truncated = true`), not
    /// an error; the return type is unchanged from `scan_schema`.
    ///
    /// # Errors
    ///
    /// Returns a stable explorer error for an invalid profile, an unsupported
    /// engine, or a failed or timed-out metadata query.
    pub fn scan_schema_with_cancel(
        &self,
        profile_id: impl AsRef<str>,
        database: impl AsRef<str>,
        cancelled: &AtomicBool,
    ) -> Result<SchemaScanRecord, ExplorerError> {
        let profile_id = profile_id.as_ref();
        let database = database.as_ref();
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let scan = self.runtime.block_on(async {
            match &explorer {
                ProfileExplorer::MySql(mysql) => {
                    mysql.scan_schema_with_cancel(database, cancelled).await
                }
                ProfileExplorer::D1(_) => Err(ConnectorError::UnsupportedOperation {
                    operation: "schema diagnostics scan",
                }),
            }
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
        // A cancelled scan is a partial result; surface it through the
        // existing `truncated` field so the app needs no new record shape.
        truncated: scan.truncated || scan.cancelled,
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
    fn a_cancelled_connector_scan_is_a_partial_record() {
        let scan = my_dbms_connectors::schema_diagnostics::SchemaScan {
            cancelled: true,
            ..Default::default()
        };
        let record = scan_record(scan);
        assert!(record.truncated, "partial scan must be visible to the app");
        assert!(record.findings.is_empty());
        assert_eq!(record.tables_examined, 0);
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

    fn d1_engine() -> (tempfile::TempDir, std::sync::Arc<ExplorerEngine>, String) {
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
                id: "scan-d1".to_owned(),
                name: "scan".to_owned(),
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
    fn d1_schema_scans_report_a_stable_unsupported_error() {
        let (_directory, engine, profile_id) = d1_engine();
        let cancelled = AtomicBool::new(true);

        assert!(matches!(
            engine.scan_schema(&profile_id, "shop1"),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.scan_schema_with_cancel(&profile_id, "shop1", &cancelled),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.scan_schema("missing", "shop1"),
            Err(ExplorerError::ProfileNotFound)
        ));
    }

    #[test]
    fn cancelled_scan_partial_record_keeps_findings_and_severity() {
        use my_dbms_connectors::schema_diagnostics::SchemaFinding;

        let scan = my_dbms_connectors::schema_diagnostics::SchemaScan {
            findings: vec![
                SchemaFinding {
                    check_id: "missing_primary_key",
                    severity: ConnectorSeverity::Warning,
                    object_name: "shops".to_owned(),
                    explanation: "No primary key".to_owned(),
                    suggested_sql: Some("ALTER TABLE `shops` ADD PRIMARY KEY (`id`)".to_owned()),
                },
                SchemaFinding {
                    check_id: "collation_mismatch",
                    severity: ConnectorSeverity::Notice,
                    object_name: "shops.name".to_owned(),
                    explanation: "Different collation".to_owned(),
                    suggested_sql: None,
                },
            ],
            tables_examined: 3,
            rows_examined: 9,
            truncated: false,
            cancelled: true,
        };

        let record = scan_record(scan);

        assert!(record.truncated, "cancellation surfaces as a partial scan");
        assert_eq!(record.tables_examined, 3);
        assert_eq!(record.rows_examined, 9);
        assert_eq!(record.findings.len(), 2);
        assert_eq!(
            record.findings[0],
            SchemaFindingRecord {
                check_id: "missing_primary_key".to_owned(),
                severity: SchemaFindingSeverity::Warning,
                object_name: "shops".to_owned(),
                explanation: "No primary key".to_owned(),
                suggested_sql: Some("ALTER TABLE `shops` ADD PRIMARY KEY (`id`)".to_owned()),
            }
        );
        assert_eq!(record.findings[1].severity, SchemaFindingSeverity::Notice);
        assert_eq!(record.findings[1].check_id, "collation_mismatch");
        assert_eq!(record.findings[1].suggested_sql, None);
    }
}
