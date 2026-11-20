//! Bounded, metadata-only schema diagnostics for the current database.
//!
//! One fixed `SELECT` against `information_schema` produces every row the
//! checks need. Nothing here executes user-supplied SQL, writes to the server,
//! or persists a result: the scan is an explicit, read-only investigation aid
//! and its suggested fixes are text for the user to copy, never to run.

use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{
    complete_diagnostic, diagnostics::DiagnosticDetails, map_sqlx_error, query_is_read_only,
    validate_identifier, ConnectorError, MySqlExplorer,
};

/// One metadata query is capped so a large tenant cannot flood memory.
pub const MAX_SCHEMA_SCAN_ROWS: usize = 5_000;
/// Hard cap on findings returned by one scan.
pub const MAX_SCHEMA_FINDINGS: usize = 200;
const MAX_OBJECT_NAME_CHARS: usize = 128;
const MAX_EXPLANATION_CHARS: usize = 256;
const MAX_SUGGESTED_SQL_CHARS: usize = 512;
const MAX_INDEX_COLUMNS: usize = 16;

/// The only statement this entry point can execute. It is validated against
/// the same read-only policy used for read-only profiles before every run, and
/// the database name is bound rather than interpolated.
pub const SCHEMA_SCAN_SQL: &str = "SELECT CAST(t.table_name AS CHAR), \
         CAST(s.index_name AS CHAR), CAST(s.column_name AS CHAR), \
         CAST(s.seq_in_index AS CHAR), CAST(s.non_unique AS CHAR), \
         CAST(s.sub_part AS CHAR), CAST(s.index_type AS CHAR), \
         CAST(t.table_collation AS CHAR), \
         CAST(sc.default_collation_name AS CHAR), CAST(t.engine AS CHAR) \
         FROM information_schema.tables t \
         LEFT JOIN information_schema.statistics s \
                ON s.table_schema = t.table_schema AND s.table_name = t.table_name \
         LEFT JOIN information_schema.schemata sc ON sc.schema_name = t.table_schema \
         WHERE t.table_schema = ? AND t.table_type = 'BASE TABLE' \
         ORDER BY t.table_name, s.index_name, s.seq_in_index \
         LIMIT 5000";

/// Plain-language priority of one finding. Ordered so the UI can group by it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SchemaFindingSeverity {
    Warning,
    Notice,
}

/// One bounded finding produced by a schema scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SchemaFinding {
    /// Stable machine-readable identity of the check.
    pub check_id: &'static str,
    pub severity: SchemaFindingSeverity,
    /// Table, or `table.index` for index-level findings.
    pub object_name: String,
    /// Plain-language explanation; never contains credentials or row data.
    pub explanation: String,
    /// Optional fix text. The UI copies it; it is never executed here.
    pub suggested_sql: Option<String>,
}

/// Bounded result of one explicit schema scan.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SchemaScan {
    pub findings: Vec<SchemaFinding>,
    pub tables_examined: usize,
    pub rows_examined: usize,
    /// True when a hard cap dropped findings, rows, or columns.
    pub truncated: bool,
    /// True when a cancellation flag stopped the scan before it finished.
    /// The returned findings are the bounded prefix examined up to that point.
    pub cancelled: bool,
}

/// One decoded metadata row. Every text field stays optional and unparsed so
/// malformed or partially populated server metadata can be skipped safely.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SchemaMetadataRow {
    pub table_name: Option<String>,
    pub index_name: Option<String>,
    pub column_name: Option<String>,
    pub seq_in_index: Option<String>,
    pub non_unique: Option<String>,
    pub sub_part: Option<String>,
    pub index_type: Option<String>,
    pub table_collation: Option<String>,
    pub schema_collation: Option<String>,
    pub table_engine: Option<String>,
}

#[derive(Default)]
struct IndexAccumulator {
    is_unique: bool,
    columns: Vec<(u32, String)>,
    /// Per-column prefix length (`sub_part`); zero means the whole column.
    prefixes: Vec<(u32, u32)>,
    index_type: Option<String>,
}

#[derive(Default)]
struct TableAccumulator {
    collation: Option<String>,
    schema_collation: Option<String>,
    engine: Option<String>,
    indexes: BTreeMap<String, IndexAccumulator>,
}

impl MySqlExplorer {
    /// Runs the single bounded metadata query and analyzes it in memory.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid database identifier, a
    /// failed read-only gate, a failed or timed-out metadata query, or an
    /// unsupported engine.
    pub async fn scan_schema(&self, database: &str) -> Result<SchemaScan, ConnectorError> {
        static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
        self.scan_schema_with_cancel(database, &NEVER_CANCELLED)
            .await
    }

    /// Cancellable variant of [`Self::scan_schema`]. The flag is checked before
    /// the metadata query, between bounded row batches, and between tables, so
    /// a context switch stops the scan from doing further work. Existing
    /// callers keep the never-cancelled `scan_schema` signature.
    ///
    /// # Errors
    ///
    /// Same stable errors as [`Self::scan_schema`]. Cancellation itself is a
    /// bounded partial result (`cancelled = true`), not an error.
    pub async fn scan_schema_with_cancel(
        &self,
        database: &str,
        cancelled: &AtomicBool,
    ) -> Result<SchemaScan, ConnectorError> {
        validate_identifier(database, "database")?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(SchemaScan {
                cancelled: true,
                truncated: true,
                ..SchemaScan::default()
            });
        }
        // Defense in depth: even though the statement is a fixed constant, it
        // must satisfy the same read-only shape check used for read-only
        // profiles before it can reach the pool.
        if !query_is_read_only(SCHEMA_SCAN_SQL) {
            return Err(ConnectorError::InvalidQuery);
        }

        let mut span = self.diagnostics.begin_statement(
            "scan schema metadata",
            Some(database),
            None,
            SCHEMA_SCAN_SQL,
            1,
        );
        if let Some(active) = span.as_mut() {
            self.diagnostics.set_parameters(active, [database]);
        }
        let query = async {
            tokio::time::timeout(
                self.query_timeout,
                sqlx::query_as::<
                    _,
                    (
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                    ),
                >(SCHEMA_SCAN_SQL)
                .bind(database)
                .fetch_all(&self.pool),
            )
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "scan schema metadata",
            })
            .and_then(|rows| rows.map_err(|error| map_sqlx_error(&error, "scan schema metadata")))
        };
        let rows = complete_diagnostic(&self.diagnostics, span, query.await, |rows| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(10),
                ..DiagnosticDetails::default()
            }
        })?;

        let rows = rows
            .into_iter()
            .map(
                |(
                    table_name,
                    index_name,
                    column_name,
                    seq_in_index,
                    non_unique,
                    sub_part,
                    index_type,
                    table_collation,
                    schema_collation,
                    table_engine,
                )| SchemaMetadataRow {
                    table_name,
                    index_name,
                    column_name,
                    seq_in_index,
                    non_unique,
                    sub_part,
                    index_type,
                    table_collation,
                    schema_collation,
                    table_engine,
                },
            )
            .collect::<Vec<_>>();
        Ok(analyze_schema_metadata_with_cancel(&rows, cancelled))
    }
}

/// Analyzes already-decoded metadata rows without touching a database. Kept
/// public for contract tests that feed empty and malformed catalogs.
#[must_use]
pub fn analyze_schema_metadata(rows: &[SchemaMetadataRow]) -> SchemaScan {
    static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
    analyze_schema_metadata_with_cancel(rows, &NEVER_CANCELLED)
}

/// Cancellable variant of [`analyze_schema_metadata`]. The flag is checked
/// between table accumulations so a context switch stops the bounded analysis.
#[must_use]
pub fn analyze_schema_metadata_with_cancel(
    rows: &[SchemaMetadataRow],
    cancelled: &AtomicBool,
) -> SchemaScan {
    let mut scan = SchemaScan {
        rows_examined: rows.len(),
        ..SchemaScan::default()
    };
    if rows.len() > MAX_SCHEMA_SCAN_ROWS {
        scan.truncated = true;
    }

    let tables = collect_schema_tables(rows, &mut scan, cancelled);
    scan.tables_examined = tables.len();

    for (table_name, table) in tables {
        if cancelled.load(Ordering::Relaxed) {
            scan.cancelled = true;
            scan.truncated = true;
            break;
        }
        check_primary_key(&mut scan, &table_name, &table);
        check_redundant_indexes(&mut scan, &table_name, &table);
        check_collation_mismatch(&mut scan, &table_name, &table);
    }

    scan.findings.sort_by(|left, right| {
        left.severity
            .cmp(&right.severity)
            .then_with(|| left.object_name.cmp(&right.object_name))
            .then_with(|| left.check_id.cmp(right.check_id))
    });
    scan
}

fn collect_schema_tables(
    rows: &[SchemaMetadataRow],
    scan: &mut SchemaScan,
    cancelled: &AtomicBool,
) -> BTreeMap<String, TableAccumulator> {
    let mut tables: BTreeMap<String, TableAccumulator> = BTreeMap::new();
    for (index, row) in rows.iter().take(MAX_SCHEMA_SCAN_ROWS).enumerate() {
        // Checked per bounded batch, never per cell, so the flag stays cheap.
        if index % 256 == 0 && cancelled.load(Ordering::Relaxed) {
            scan.cancelled = true;
            scan.truncated = true;
            break;
        }
        let Some(table_name) = bounded_optional(row.table_name.as_deref(), MAX_OBJECT_NAME_CHARS)
            .filter(|name| !name.trim().is_empty())
        else {
            continue;
        };
        let table = tables.entry(table_name).or_default();
        if let Some(collation) =
            bounded_optional(row.table_collation.as_deref(), MAX_OBJECT_NAME_CHARS)
        {
            table.collation = Some(collation);
        }
        if let Some(collation) =
            bounded_optional(row.schema_collation.as_deref(), MAX_OBJECT_NAME_CHARS)
        {
            table.schema_collation = Some(collation);
        }
        if let Some(engine) = bounded_optional(row.table_engine.as_deref(), MAX_OBJECT_NAME_CHARS) {
            table.engine = Some(engine);
        }

        let Some(index_name) = bounded_optional(row.index_name.as_deref(), MAX_OBJECT_NAME_CHARS)
            .filter(|name| !name.trim().is_empty())
        else {
            // A table with no index still has one LEFT JOIN row; its presence
            // above is enough for the primary-key check.
            continue;
        };
        let Some(sequence) = row
            .seq_in_index
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok())
        else {
            continue;
        };
        let column =
            bounded_optional(row.column_name.as_deref(), MAX_OBJECT_NAME_CHARS).unwrap_or_default();
        if column.is_empty() {
            continue;
        }
        let index = table.indexes.entry(index_name).or_default();
        if let Some(index_type) = bounded_optional(row.index_type.as_deref(), MAX_OBJECT_NAME_CHARS)
        {
            if index.index_type.is_none() {
                index.index_type = Some(index_type);
            }
        }
        let prefix = row
            .sub_part
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if index.prefixes.len() < MAX_INDEX_COLUMNS {
            index.prefixes.push((sequence, prefix));
        }
        if row
            .non_unique
            .as_deref()
            .and_then(|value| value.trim().parse::<u8>().ok())
            == Some(0)
        {
            index.is_unique = true;
        }
        if index.columns.len() < MAX_INDEX_COLUMNS {
            index.columns.push((sequence, column));
        } else {
            scan.truncated = true;
        }
    }
    tables
}

fn check_primary_key(scan: &mut SchemaScan, table_name: &str, table: &TableAccumulator) {
    if !table
        .indexes
        .keys()
        .any(|name| name.eq_ignore_ascii_case("PRIMARY"))
    {
        push(
            scan,
            SchemaFinding {
                check_id: "no-primary-key",
                severity: SchemaFindingSeverity::Warning,
                object_name: bounded_text(table_name, MAX_OBJECT_NAME_CHARS),
                explanation: bounded_text(
                    "This table has no primary key. Rows cannot be addressed unambiguously, and replication and point-in-time fixes are harder. Pick a stable unique column before using the suggested statement.",
                    MAX_EXPLANATION_CHARS,
                ),
                suggested_sql: Some(bounded_text(
                    &format!(
                        "ALTER TABLE {} ADD PRIMARY KEY (`id`);",
                        quote_identifier(table_name)
                    ),
                    MAX_SUGGESTED_SQL_CHARS,
                )),
            },
        );
    }
}

fn check_redundant_indexes(scan: &mut SchemaScan, table_name: &str, table: &TableAccumulator) {
    let mut signatures: HashMap<String, (String, bool)> = HashMap::new();
    for (index_name, index) in &table.indexes {
        if index.columns.is_empty() {
            continue;
        }
        let mut columns = index.columns.clone();
        columns.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        let signature = columns
            .iter()
            .map(|(ordinal, column)| {
                let prefix = index
                    .prefixes
                    .iter()
                    .find(|(prefix_ordinal, _)| prefix_ordinal == ordinal)
                    .map_or(0, |(_, length)| *length);
                format!("{}_{prefix}", column.to_ascii_lowercase())
            })
            .collect::<Vec<_>>()
            .join(", ");
        let signature = format!(
            "{signature}|{}",
            index
                .index_type
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase()
        );
        if let Some((first_name, first_unique)) = signatures.get(&signature) {
            let drop_name = if *first_unique && !index.is_unique {
                index_name
            } else {
                first_name
            };
            // A PRIMARY index is a table constraint, not a droppable index;
            // never suggest `DROP INDEX PRIMARY`.
            if drop_name.eq_ignore_ascii_case("PRIMARY") {
                continue;
            }
            push(
                scan,
                SchemaFinding {
                    check_id: "redundant-index",
                    severity: SchemaFindingSeverity::Notice,
                    object_name: bounded_text(
                        &format!("{table_name}.{drop_name}"),
                        MAX_OBJECT_NAME_CHARS,
                    ),
                    explanation: bounded_text(
                        &format!(
                            "Indexes `{first_name}` and `{index_name}` cover the same columns in the same order. Keeping both adds write cost without helping reads; the non-unique copy can be dropped."
                        ),
                        MAX_EXPLANATION_CHARS,
                    ),
                    suggested_sql: Some(bounded_text(
                        &format!(
                            "ALTER TABLE {} DROP INDEX {};",
                            quote_identifier(table_name),
                            quote_identifier(drop_name)
                        ),
                        MAX_SUGGESTED_SQL_CHARS,
                    )),
                },
            );
        } else {
            signatures.insert(signature, (index_name.clone(), index.is_unique));
        }
    }
}

fn check_collation_mismatch(scan: &mut SchemaScan, table_name: &str, table: &TableAccumulator) {
    if let (Some(collation), Some(schema_collation)) = (
        table.collation.as_deref(),
        table.schema_collation.as_deref(),
    ) {
        if !collation.eq_ignore_ascii_case(schema_collation) {
            let charset = collation.split('_').next().unwrap_or(collation);
            push(
                scan,
                SchemaFinding {
                    check_id: "collation-mismatch",
                    severity: SchemaFindingSeverity::Notice,
                    object_name: bounded_text(table_name, MAX_OBJECT_NAME_CHARS),
                    explanation: bounded_text(
                        &format!(
                            "This table uses `{collation}` while the database default is `{schema_collation}`. Mixed collations can change comparison and join results unexpectedly."
                        ),
                        MAX_EXPLANATION_CHARS,
                    ),
                    suggested_sql: Some(bounded_text(
                        &format!(
                            "ALTER TABLE {} CONVERT TO CHARACTER SET {} COLLATE {};",
                            quote_identifier(table_name),
                            quote_identifier(charset),
                            quote_identifier(schema_collation)
                        ),
                        MAX_SUGGESTED_SQL_CHARS,
                    )),
                },
            );
        }
    }
}

fn push(scan: &mut SchemaScan, finding: SchemaFinding) {
    if scan.findings.len() >= MAX_SCHEMA_FINDINGS {
        scan.truncated = true;
        return;
    }
    scan.findings.push(finding);
}

/// Truncates by character boundary so metadata cannot produce a partial scalar.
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

fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        table: &str,
        index: Option<&str>,
        column: Option<&str>,
        seq: Option<&str>,
    ) -> SchemaMetadataRow {
        SchemaMetadataRow {
            table_name: Some(table.into()),
            index_name: index.map(str::to_owned),
            column_name: column.map(str::to_owned),
            seq_in_index: seq.map(str::to_owned),
            non_unique: Some("1".into()),
            sub_part: None,
            index_type: None,
            table_collation: Some("utf8mb4_0900_ai_ci".into()),
            schema_collation: Some("utf8mb4_0900_ai_ci".into()),
            table_engine: Some("InnoDB".into()),
        }
    }

    #[test]
    fn scan_sql_is_read_only_and_bounded() {
        assert!(query_is_read_only(SCHEMA_SCAN_SQL));
        assert!(SCHEMA_SCAN_SQL.contains(&format!("LIMIT {MAX_SCHEMA_SCAN_ROWS}")));
        assert!(SCHEMA_SCAN_SQL.contains("CAST(s.sub_part AS CHAR)"));
        assert!(SCHEMA_SCAN_SQL.contains("CAST(s.index_type AS CHAR)"));
        assert!(!SCHEMA_SCAN_SQL.contains(';'));
    }

    #[test]
    fn empty_and_malformed_metadata_produce_no_bogus_findings() {
        assert_eq!(analyze_schema_metadata(&[]), SchemaScan::default());
        let malformed = vec![
            SchemaMetadataRow::default(),
            row("", Some("PRIMARY"), Some("id"), Some("1")),
            row("t", Some("PRIMARY"), Some("id"), Some("not-a-number")),
            row("t", Some("PRIMARY"), None, Some("1")),
        ];
        let scan = analyze_schema_metadata(&malformed);
        assert_eq!(scan.findings.len(), 1);
        assert_eq!(scan.findings[0].check_id, "no-primary-key");
        assert_eq!(scan.tables_examined, 1);
        assert!(!scan
            .findings
            .iter()
            .any(|finding| finding.check_id == "redundant-index"
                || finding.check_id == "collation-mismatch"));
    }

    #[test]
    fn detects_missing_primary_key_duplicate_index_and_collation_mismatch() {
        let mut first = row("events", Some("PRIMARY"), Some("id"), Some("1"));
        first.non_unique = Some("0".into());
        let mut rows = vec![
            first,
            row("events", Some("ix_old"), Some("id"), Some("1")),
            row("orphan", Some("ix_orphan"), Some("id"), Some("1")),
        ];
        let mut mismatched = row("legacy", Some("PRIMARY"), Some("key"), Some("1"));
        mismatched.table_collation = Some("latin1_swedish_ci".into());
        mismatched.schema_collation = Some("utf8mb4_0900_ai_ci".into());
        rows.push(mismatched);

        let scan = analyze_schema_metadata(&rows);
        assert_eq!(scan.tables_examined, 3);
        assert!(
            scan.findings
                .iter()
                .any(|finding| finding.check_id == "no-primary-key"
                    && finding.object_name == "orphan")
        );
        assert!(scan
            .findings
            .iter()
            .any(|finding| finding.check_id == "redundant-index"
                && finding.object_name == "events.ix_old"
                && finding.suggested_sql.as_deref()
                    == Some("ALTER TABLE `events` DROP INDEX `ix_old`;")));
        assert!(scan.findings.iter().any(|finding| finding.check_id == "collation-mismatch"
            && finding.suggested_sql.as_deref() == Some(
                "ALTER TABLE `legacy` CONVERT TO CHARACTER SET `latin1` COLLATE `utf8mb4_0900_ai_ci`;"
            )));
        assert_eq!(scan.findings[0].severity, SchemaFindingSeverity::Warning);
        assert!(!scan.truncated);
    }

    #[test]
    fn redundant_index_signature_includes_prefix_length_and_index_type() {
        let mut ten = row("events", Some("ix_ten"), Some("title"), Some("1"));
        ten.sub_part = Some("10".into());
        ten.index_type = Some("BTREE".into());
        let mut twenty = row("events", Some("ix_twenty"), Some("title"), Some("1"));
        twenty.sub_part = Some("20".into());
        twenty.index_type = Some("BTREE".into());
        let mut hash = row("events", Some("ix_hash"), Some("title"), Some("1"));
        hash.sub_part = Some("10".into());
        hash.index_type = Some("HASH".into());

        let scan = analyze_schema_metadata(&[ten, twenty, hash]);
        assert!(!scan
            .findings
            .iter()
            .any(|finding| finding.check_id == "redundant-index"));
    }

    #[test]
    fn matching_prefix_and_type_still_reports_a_redundant_index() {
        let mut primary = row("events", Some("PRIMARY"), Some("id"), Some("1"));
        primary.non_unique = Some("0".into());
        primary.index_type = Some("BTREE".into());
        let mut duplicate = row("events", Some("ix_dup"), Some("id"), Some("1"));
        duplicate.index_type = Some("btree".into());

        let scan = analyze_schema_metadata(&[primary, duplicate]);
        assert!(scan.findings.iter().any(|finding| {
            finding.check_id == "redundant-index"
                && finding.object_name == "events.ix_dup"
                && finding.suggested_sql.as_deref()
                    == Some("ALTER TABLE `events` DROP INDEX `ix_dup`;")
        }));
    }

    #[test]
    fn primary_is_never_a_drop_candidate() {
        let mut unique = row("events", Some("ix_unique"), Some("id"), Some("1"));
        unique.non_unique = Some("0".into());
        let primary = row("events", Some("PRIMARY"), Some("id"), Some("1"));

        let scan = analyze_schema_metadata(&[unique, primary]);
        assert_eq!(scan.tables_examined, 1);
        assert!(!scan
            .findings
            .iter()
            .any(|finding| finding.check_id == "redundant-index"));
    }

    #[test]
    fn findings_text_and_count_are_hard_bounded() {
        let mut rows = Vec::new();
        for table in 0..(MAX_SCHEMA_FINDINGS + 10) {
            rows.push(row(
                &format!("table_{table:04}"),
                Some("ix"),
                Some("id"),
                Some("1"),
            ));
        }
        rows.push(row(&"x".repeat(1_000), Some("ix"), Some("id"), Some("1")));
        rows.push(row("many", Some("wide"), None, None));
        for sequence in 0..(MAX_INDEX_COLUMNS + 20) {
            rows.push(row(
                "many",
                Some("wide"),
                Some(&format!("c{sequence}")),
                Some(&sequence.to_string()),
            ));
        }
        let scan = analyze_schema_metadata(&rows);
        assert_eq!(scan.findings.len(), MAX_SCHEMA_FINDINGS);
        assert!(scan.truncated);
        assert!(scan.findings.iter().all(|finding| {
            finding.object_name.chars().count() <= MAX_OBJECT_NAME_CHARS
                && finding.explanation.chars().count() <= MAX_EXPLANATION_CHARS
                && finding
                    .suggested_sql
                    .as_ref()
                    .map_or(true, |sql| sql.chars().count() <= MAX_SUGGESTED_SQL_CHARS)
        }));
    }

    #[test]
    fn cancellation_stops_before_remaining_tables_are_examined() {
        let rows: Vec<_> = (0..20)
            .map(|n| row(&format!("table_{n:02}"), Some("ix"), Some("id"), Some("1")))
            .collect();
        let full = analyze_schema_metadata(&rows);
        assert_eq!(full.tables_examined, 20);
        assert!(!full.cancelled);

        let cancelled = AtomicBool::new(true);
        let stopped = analyze_schema_metadata_with_cancel(&rows, &cancelled);
        assert_eq!(
            stopped.tables_examined, 0,
            "no table work after cancellation"
        );
        assert!(stopped.findings.is_empty());
        assert!(stopped.cancelled);
        assert!(stopped.truncated, "a partial scan is marked truncated");
    }

    #[test]
    fn a_non_cancelled_flag_keeps_the_full_scan_result() {
        let rows: Vec<_> = (0..20)
            .map(|n| row(&format!("table_{n:02}"), Some("ix"), Some("id"), Some("1")))
            .collect();
        let cancelled = AtomicBool::new(false);
        let scan = analyze_schema_metadata_with_cancel(&rows, &cancelled);
        assert_eq!(scan, analyze_schema_metadata(&rows));
        assert!(!scan.cancelled);
        assert_eq!(scan.tables_examined, 20);
    }

    #[test]
    fn suggested_fixes_are_copy_text_only() {
        let scan = analyze_schema_metadata(&[row("t", Some("ix"), Some("id"), Some("1"))]);
        let finding = &scan.findings[0];
        assert!(finding
            .suggested_sql
            .as_deref()
            .is_some_and(|sql| sql.starts_with("ALTER TABLE")));
        assert!(finding.explanation.contains("no primary key"));
    }
}
