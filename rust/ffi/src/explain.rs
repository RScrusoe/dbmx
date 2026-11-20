//! Rust-only EXPLAIN plan helpers.
//!
//! Nothing in this module is exposed through `UniFFI`: the Swift ABI is
//! untouched. The Rune console calls the `ExplorerEngine` entry point in
//! `lib.rs`, which uses these helpers to build the prefixed SQL, enforce the
//! ANALYZE policy gate, and project the bounded JSON plan into a typed tree.

use my_dbms_connectors::{ExplainPlan, TableCellValue, TablePage};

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
    Ok(if analyze {
        format!("EXPLAIN ANALYZE FORMAT=JSON {sql}")
    } else {
        format!("EXPLAIN FORMAT=JSON {sql}")
    })
}

/// Rust-only failure modes for projecting an EXPLAIN page. Kept separate from
/// `ExplorerError` so a truncated plan is never reported as malformed JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplainPlanError {
    /// The cell was not a valid bounded JSON plan document.
    Decode,
    /// The connector truncated the plan cell before the FFI saw it. A partial
    /// JSON document would fail strict validation, so parsing is not attempted.
    TooLarge,
}

/// Check the cell's own truncation flag before strict parsing. Real plans often
/// exceed the ordinary 1 KiB grid-cell preview, and a truncated document is
/// never valid JSON; feeding it to `parse_explain_plan` produces a misleading
/// generic decode error for most real plans.
pub fn plan_from_page_detailed(
    page: &TablePage,
    analyze: bool,
) -> Result<ExplainPlan, ExplainPlanError> {
    let cell = page
        .rows
        .first()
        .and_then(|row| row.first())
        .ok_or(ExplainPlanError::Decode)?;
    let (json, truncated) = match cell {
        TableCellValue::Json { value, truncated } | TableCellValue::Text { value, truncated } => {
            (value.as_str(), *truncated)
        }
        TableCellValue::Null => return Ok(ExplainPlan::default()),
        _ => return Err(ExplainPlanError::Decode),
    };
    if truncated {
        return Err(ExplainPlanError::TooLarge);
    }
    my_dbms_connectors::parse_explain_plan(json, analyze).map_err(|_| ExplainPlanError::Decode)
}

/// Projects the first cell of a bounded `EXPLAIN FORMAT=JSON` result into the
/// typed plan tree. The single JSON cell is the only supported shape; anything
/// else is a redacted decode failure. A truncated cell maps to `Explorer` so it
/// is distinguishable from a malformed plan (`QueryDecode`) without changing
/// the exported `ExplorerError` enum.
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
    fn analyze_prefix_is_allowed_only_for_policy_read_statements() {
        assert_eq!(
            build_explain_sql("SELECT * FROM t", true).unwrap(),
            "EXPLAIN ANALYZE FORMAT=JSON SELECT * FROM t"
        );
        assert_eq!(
            build_explain_sql("WITH c AS (SELECT 1) SELECT * FROM c", true).unwrap(),
            "EXPLAIN ANALYZE FORMAT=JSON WITH c AS (SELECT 1) SELECT * FROM c"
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
