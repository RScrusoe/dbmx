//! Rust-only EXPLAIN plan helpers.
//!
//! Nothing in this module is exposed through `UniFFI`: the Swift ABI is
//! untouched. The Rune console calls the `ExplorerEngine` entry point in
//! `lib.rs`, which uses these helpers to build the prefixed SQL, enforce the
//! ANALYZE policy gate, and project either the bounded JSON plan (plain EXPLAIN)
//! or the TREE output (EXPLAIN ANALYZE) into a typed tree.

use my_dbms_connectors::{ExplainPlan, ServerVersion, TableCellValue, TablePage};

use crate::ExplorerError;

/// Builds the `EXPLAIN FORMAT=JSON` statement for one already-selected SQL
/// statement. `ANALYZE` is included only when the statement is classified as a
/// read by the exact same single-statement policy used for read-only profiles,
/// never by the profile's access mode: `MySQL` executes the target of `ANALYZE`,
/// so a read-write profile must not analyze a multi-table `UPDATE`/`DELETE`.
///
/// `Err(())` means ANALYZE was requested for a non-read statement; callers map
/// it to a redacted `InvalidQuery`.
///
/// # Errors
/// Returns `Err(())` when `ANALYZE` was requested for a statement the shared
/// single-statement policy does not classify as a read.
#[allow(clippy::result_unit_err)] // ABI-stable unit error is mapped by lib.rs; owned elsewhere
pub fn build_explain_sql(sql: &str, analyze: bool) -> Result<String, ()> {
    if analyze && !my_dbms_connectors::query_is_read_only(sql) {
        return Err(());
    }
    // Bare ANALYZE keeps compatibility with 8.0.18–20. The version-aware
    // builder explicitly requests TREE where the syntax is supported.
    Ok(if analyze {
        format!("EXPLAIN ANALYZE {sql}")
    } else {
        format!("EXPLAIN FORMAT=JSON {sql}")
    })
}

/// Failure modes for the version-aware EXPLAIN SQL builder.
// Additive API: callers adopt this helper when they have a server version; the
// pre-existing signature stays intact for current callers and tests.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainSqlVersionError {
    /// ANALYZE was requested for a statement the read-only policy refuses.
    NonReadStatement,
    /// The connected server is known and predates `EXPLAIN ANALYZE`.
    AnalyzeUnsupported,
}

impl ExplainSqlVersionError {
    /// Stable, user-facing message suitable for the console.
    #[allow(dead_code)]
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::NonReadStatement => "EXPLAIN ANALYZE requires a single read statement",
            Self::AnalyzeUnsupported => "EXPLAIN ANALYZE requires MySQL 8.0.18+",
        }
    }
}

/// Additive, version-aware form of [`build_explain_sql`]. Callers that know the
/// server version (via `MySqlExplorer::server_version()`) can refuse ANALYZE
/// on servers older than 8.0.18 with a clear message instead of surfacing a
/// server syntax error. Modern servers accept an explicit TREE format, which
/// works even when the server's default `explain_format` is JSON.
///
/// # Errors
/// Returns `Err` when ANALYZE is requested for a non-read statement or on a
/// known server too old for `EXPLAIN ANALYZE`.
#[allow(dead_code)]
pub fn build_explain_sql_with_version(
    sql: &str,
    analyze: bool,
    version: Option<&ServerVersion>,
) -> Result<String, ExplainSqlVersionError> {
    if analyze {
        if !my_dbms_connectors::query_is_read_only(sql) {
            return Err(ExplainSqlVersionError::NonReadStatement);
        }
        if version.is_some_and(|version| !version.supports_explain_analyze()) {
            return Err(ExplainSqlVersionError::AnalyzeUnsupported);
        }
        let explicit_tree = ServerVersion {
            major: 8,
            minor: 0,
            patch: 21,
        };
        if version.is_some_and(|version| *version >= explicit_tree) {
            return Ok(format!("EXPLAIN ANALYZE FORMAT=TREE {sql}"));
        }
    }
    build_explain_sql(sql, analyze).map_err(|()| ExplainSqlVersionError::NonReadStatement)
}

/// Rust-only failure modes for projecting an EXPLAIN page. Kept separate from
/// `ExplorerError` so a truncated plan is never reported as malformed JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainPlanError {
    /// The cell was not a valid bounded JSON or TREE plan document.
    Decode,
    /// The connector truncated the plan cell before the FFI saw it. A partial
    /// JSON document would fail strict validation, so parsing is not attempted.
    TooLarge,
}

/// Check the cell's own truncation flag before parsing. Real plans often
/// exceed the ordinary 1 KiB grid-cell preview, and a truncated document would
/// produce a misleading generic decode error for most real plans. Plain
/// `EXPLAIN FORMAT=JSON` carries a JSON cell; `EXPLAIN ANALYZE` always returns
/// TREE text, so the two formats use different bounded parsers.
pub fn plan_from_page_detailed(
    page: &TablePage,
    analyze: bool,
) -> Result<ExplainPlan, ExplainPlanError> {
    let cell = page
        .rows
        .first()
        .and_then(|row| row.first())
        .ok_or(ExplainPlanError::Decode)?;
    let (text, truncated) = match cell {
        TableCellValue::Json { value, truncated } | TableCellValue::Text { value, truncated } => {
            (value.as_str(), *truncated)
        }
        TableCellValue::Null => return Ok(ExplainPlan::default()),
        _ => return Err(ExplainPlanError::Decode),
    };
    if truncated {
        return Err(ExplainPlanError::TooLarge);
    }
    if analyze {
        Ok(my_dbms_connectors::explain_tree::parse_explain_tree_plan(
            text, analyze,
        ))
    } else {
        my_dbms_connectors::parse_explain_plan(text, analyze).map_err(|_| ExplainPlanError::Decode)
    }
}

/// Projects the first cell of a bounded EXPLAIN result into the typed plan
/// tree: a JSON cell for plain `EXPLAIN FORMAT=JSON`, a TREE text cell for
/// `EXPLAIN ANALYZE`. Any other shape is a redacted decode failure. A truncated
/// cell maps to `Explorer` so it is distinguishable from a malformed plan
/// (`QueryDecode`) without changing the exported `ExplorerError` enum.
///
/// # Errors
/// Returns `ExplorerError::QueryDecode` for a missing or malformed plan cell,
/// or `ExplorerError::Explorer` when the cell was truncated before decoding.
pub fn plan_from_page(page: &TablePage, analyze: bool) -> Result<ExplainPlan, ExplorerError> {
    plan_from_page_detailed(page, analyze).map_err(|error| match error {
        ExplainPlanError::Decode => ExplorerError::QueryDecode,
        ExplainPlanError::TooLarge => ExplorerError::Explorer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_explain_prefixes_format_json() {
        assert_eq!(
            build_explain_sql("SELECT 1", false).unwrap(),
            "EXPLAIN FORMAT=JSON SELECT 1"
        );
    }

    #[test]
    fn analyze_sql_never_requests_an_invalid_format() {
        let analyze_sql = build_explain_sql("SELECT * FROM t", true).unwrap();
        assert_eq!(analyze_sql, "EXPLAIN ANALYZE SELECT * FROM t");
        assert!(!analyze_sql.contains("FORMAT"), "{analyze_sql}");
        let plain_sql = build_explain_sql("SELECT * FROM t", false).unwrap();
        assert_eq!(plain_sql, "EXPLAIN FORMAT=JSON SELECT * FROM t");
        assert!(plain_sql.contains("FORMAT=JSON"));
    }

    #[test]
    fn analyze_prefix_is_allowed_only_for_policy_read_statements() {
        assert_eq!(
            build_explain_sql("SELECT * FROM t", true).unwrap(),
            "EXPLAIN ANALYZE SELECT * FROM t"
        );
        assert_eq!(
            build_explain_sql("WITH c AS (SELECT 1) SELECT * FROM c", true).unwrap(),
            "EXPLAIN ANALYZE WITH c AS (SELECT 1) SELECT * FROM c"
        );
        for sql in [
            "UPDATE t SET x = 1",
            "DELETE FROM t WHERE id = 1",
            "WITH c AS (SELECT 1) UPDATE t SET x = 1",
            "EXPLAIN ANALYZE UPDATE t SET x = 1",
            "SELECT 1; UPDATE t SET x = 1",
        ] {
            assert_eq!(
                build_explain_sql(sql, true),
                Err(()),
                "must refuse ANALYZE: {sql}"
            );
            // A plain (non-ANALYZE) EXPLAIN of the same text is still allowed to
            // flow through the connector's own policy, so it is built here.
            assert!(build_explain_sql(sql, false).is_ok());
        }
    }

    fn version(major: u32, minor: u32, patch: u32) -> ServerVersion {
        ServerVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn version_aware_analyze_refused_on_servers_older_than_8_0_18() {
        let old = version(8, 0, 17);
        let error = build_explain_sql_with_version("SELECT * FROM t", true, Some(&old))
            .expect_err("8.0.17 predates EXPLAIN ANALYZE");
        assert_eq!(error, ExplainSqlVersionError::AnalyzeUnsupported);
        assert_eq!(error.message(), "EXPLAIN ANALYZE requires MySQL 8.0.18+");

        let supported = version(8, 0, 18);
        assert_eq!(
            build_explain_sql_with_version("SELECT * FROM t", true, Some(&supported)).unwrap(),
            "EXPLAIN ANALYZE SELECT * FROM t"
        );
    }

    #[test]
    fn version_aware_keeps_original_behavior_for_unknown_versions_and_plain_explain() {
        assert_eq!(
            build_explain_sql_with_version("SELECT * FROM t", true, None).unwrap(),
            build_explain_sql("SELECT * FROM t", true).unwrap()
        );
        let ancient = version(5, 7, 44);
        assert_eq!(
            build_explain_sql_with_version("SELECT * FROM t", false, Some(&ancient)).unwrap(),
            "EXPLAIN FORMAT=JSON SELECT * FROM t"
        );
        assert_eq!(
            build_explain_sql_with_version("UPDATE t SET x = 1", true, Some(&ancient)),
            Err(ExplainSqlVersionError::NonReadStatement)
        );
    }

    #[test]
    fn modern_analyze_requests_tree_even_when_server_default_can_be_json() {
        for version in [version(8, 0, 21), version(8, 4, 0), version(9, 0, 0)] {
            let sql = build_explain_sql_with_version("SELECT * FROM t", true, Some(&version))
                .expect("supports explicit TREE");
            assert_eq!(sql, "EXPLAIN ANALYZE FORMAT=TREE SELECT * FROM t");
            assert!(my_dbms_connectors::query_is_read_only(&sql));
        }
        assert_eq!(
            build_explain_sql_with_version("SELECT * FROM t", true, Some(&version(8, 0, 20)))
                .expect("supports bare ANALYZE"),
            "EXPLAIN ANALYZE SELECT * FROM t"
        );
    }

    fn page_with_cell(cell: TableCellValue) -> TablePage {
        TablePage {
            columns: Vec::new(),
            rows: vec![vec![cell]],
            offset: 0,
            page_size: 1,
            has_more: false,
            metrics: my_dbms_connectors::TableLoadMetrics::default(),
            effective_sort: None,
        }
    }

    #[test]
    fn plan_from_page_reads_json_and_text_cells() {
        let json = r#"{"query_block":{"table":{"table_name":"t"}}}"#;
        for cell in [
            TableCellValue::Json {
                value: json.into(),
                truncated: false,
            },
            TableCellValue::Text {
                value: json.into(),
                truncated: false,
            },
        ] {
            let plan = plan_from_page(&page_with_cell(cell), false).unwrap();
            assert!(plan.root.is_some());
        }
    }

    #[test]
    fn plan_from_page_uses_tree_parser_for_analyze_cells() {
        let tree = "\
-> Filter: (t3.i > 8)  (cost=1.75 rows=5) (actual time=0.019..0.021 rows=6 loops=1)\
    \n    -> Table scan on t3  (cost=1.75 rows=15) (actual time=0.017..0.019 rows=15 loops=1)";
        let page = page_with_cell(TableCellValue::Text {
            value: tree.into(),
            truncated: false,
        });
        let plan = plan_from_page(&page, true).unwrap();
        assert!(plan.analyze);
        assert_eq!(plan.node_count, 2);
        let root = plan.root.unwrap();
        assert_eq!(root.operation, "Filter: (t3.i > 8)");
        assert_eq!(root.actual_rows, Some(6));
        assert!((root.actual_time_ms.unwrap() - 0.021).abs() < 0.000_001);
        assert_eq!(root.children[0].operation, "Table scan on t3");
        assert_eq!(root.children[0].actual_rows, Some(15));
    }

    #[test]
    fn truncated_analyze_cells_are_still_reported_as_too_large() {
        let page = page_with_cell(TableCellValue::Text {
            value: "-> Filter: (".into(),
            truncated: true,
        });
        assert!(matches!(
            plan_from_page_detailed(&page, true),
            Err(ExplainPlanError::TooLarge)
        ));
    }

    #[test]
    fn truncated_plan_cells_are_reported_as_too_large_not_as_bad_json() {
        let page = page_with_cell(TableCellValue::Json {
            value: r#"{"query_block":{"table":{"table_name":"orders""#.into(),
            truncated: true,
        });
        assert!(matches!(
            plan_from_page_detailed(&page, false),
            Err(ExplainPlanError::TooLarge)
        ));
        assert!(matches!(
            plan_from_page(&page, false),
            Err(ExplorerError::Explorer)
        ));

        let text = page_with_cell(TableCellValue::Text {
            value: "{".into(),
            truncated: true,
        });
        assert!(matches!(
            plan_from_page_detailed(&text, false),
            Err(ExplainPlanError::TooLarge)
        ));
    }

    #[test]
    fn a_complete_plan_cell_still_uses_strict_parsing() {
        let json = r#"{"query_block":{"table":{"table_name":"t"}}}"#;
        let good = page_with_cell(TableCellValue::Json {
            value: json.into(),
            truncated: false,
        });
        assert!(plan_from_page_detailed(&good, false).is_ok());

        let bad = page_with_cell(TableCellValue::Json {
            value: "{".into(),
            truncated: false,
        });
        assert!(matches!(
            plan_from_page_detailed(&bad, false),
            Err(ExplainPlanError::Decode)
        ));
    }

    #[test]
    fn plan_from_page_rejects_wrong_shapes() {
        let empty = TablePage {
            columns: Vec::new(),
            rows: Vec::new(),
            offset: 0,
            page_size: 1,
            has_more: false,
            metrics: my_dbms_connectors::TableLoadMetrics::default(),
            effective_sort: None,
        };
        assert!(matches!(
            plan_from_page(&empty, false),
            Err(ExplorerError::QueryDecode)
        ));
        assert!(matches!(
            plan_from_page(&page_with_cell(TableCellValue::SignedInteger(1)), false),
            Err(ExplorerError::QueryDecode)
        ));
        assert!(matches!(
            plan_from_page(
                &page_with_cell(TableCellValue::Text {
                    value: "{".into(),
                    truncated: false,
                }),
                false
            ),
            Err(ExplorerError::QueryDecode)
        ));
    }
}
