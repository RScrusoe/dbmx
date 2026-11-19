//! Rust-only EXPLAIN plan helpers.
//!
//! Nothing in this module is exposed through UniFFI: the Swift ABI is
//! untouched. The Rune console calls the `ExplorerEngine` entry point in
//! `lib.rs`, which uses these helpers to build the prefixed SQL, enforce the
//! ANALYZE policy gate, and project the bounded JSON plan into a typed tree.

use my_dbms_connectors::{ExplainPlan, TableCellValue, TablePage};

use crate::ExplorerError;

/// Builds the `EXPLAIN FORMAT=JSON` statement for one already-selected SQL
/// statement. `ANALYZE` is included only when the statement is classified as a
/// read by the exact same single-statement policy used for read-only profiles,
/// never by the profile's access mode: MySQL executes the target of `ANALYZE`,
/// so a read-write profile must not analyze a multi-table `UPDATE`/`DELETE`.
///
/// `Err(())` means ANALYZE was requested for a non-read statement; callers map
/// it to a redacted `InvalidQuery`.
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

/// Projects the first cell of a bounded `EXPLAIN FORMAT=JSON` result into the
/// typed plan tree. The single JSON cell is the only supported shape; anything
/// else is a redacted decode failure.
pub fn plan_from_page(page: &TablePage, analyze: bool) -> Result<ExplainPlan, ExplorerError> {
    let cell = page
        .rows
        .first()
        .and_then(|row| row.first())
        .ok_or(ExplorerError::QueryDecode)?;
    let json = match cell {
        TableCellValue::Json { value, .. } | TableCellValue::Text { value, .. } => value.as_str(),
        TableCellValue::Null => return Ok(ExplainPlan::default()),
        _ => return Err(ExplorerError::QueryDecode),
    };
    my_dbms_connectors::parse_explain_plan(json, analyze).map_err(|_| ExplorerError::QueryDecode)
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
            metrics: Default::default(),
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
    fn plan_from_page_rejects_wrong_shapes() {
        let empty = TablePage {
            columns: Vec::new(),
            rows: Vec::new(),
            offset: 0,
            page_size: 1,
            has_more: false,
            metrics: Default::default(),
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
