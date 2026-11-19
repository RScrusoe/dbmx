//! Typed exact-cell intents for Rune grid context menus.
//!
//! Menu callbacks only describe a bounded page target and requested action.
//! The host remains responsible for clipboard access, full-value reads,
//! filter mutation, timestamp conversion, and scratchpad state.

use super::{is_timestamp_type, GridState};
use crate::filter_editor::{available_operators, FilterOperator};
use my_dbms_ffi::TableColumnRecord;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CellValue {
    Null,
    Complete(String),
    /// The page contains a display preview; the host must resolve the full
    /// value before any action that requires canonical cell contents.
    Truncated,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellTarget {
    pub table_key: String,
    pub schema_generation: u64,
    pub source_row: usize,
    pub schema_column: usize,
    pub column_identity: String,
    pub column_name: String,
    pub data_type: String,
    pub value: CellValue,
}

/// One-hop FK target resolved from the in-memory schema catalog. Composite or
/// ambiguous keys never produce one of these, so the pair is unambiguous.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelatedTable {
    pub table: String,
    pub column: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellMenuIntent {
    CopyValue,
    Filter(FilterOperator),
    CopyFilterClause,
    AddToScratchpad,
    CopyLocalIso,
    Open,
    OpenRelatedRow,
    DeleteRow(usize),
}

impl CellMenuIntent {
    pub fn label(self) -> String {
        match self {
            Self::CopyValue => "Copy value".into(),
            Self::Filter(FilterOperator::IsNull) => "Filter: Is null".into(),
            Self::Filter(FilterOperator::IsNotNull) => "Filter: Is not null".into(),
            Self::Filter(FilterOperator::Equal) => "Filter = this value".into(),
            Self::Filter(FilterOperator::NotEqual) => "Filter ≠ this value".into(),
            Self::Filter(operator) => format!("Filter: {}", compact_operator_label(operator)),
            Self::CopyFilterClause => "Copy as filter clause".into(),
            Self::AddToScratchpad => "Add to scratchpad".into(),
            Self::CopyLocalIso => "Copy as local ISO".into(),
            Self::Open => "Open".into(),
            Self::OpenRelatedRow => "Open referenced row".into(),
            Self::DeleteRow(1) => "Delete Row".into(),
            Self::DeleteRow(count) => format!("Delete {count} Rows"),
        }
    }
}

fn compact_operator_label(operator: FilterOperator) -> &'static str {
    match operator {
        FilterOperator::Contains => "contains",
        FilterOperator::DoesNotContain => "excludes",
        FilterOperator::StartsWith => "starts with",
        FilterOperator::DoesNotStartWith => "not starts with",
        FilterOperator::EndsWith => "ends with",
        FilterOperator::DoesNotEndWith => "not ends with",
        FilterOperator::MatchesRegex => "matches regex",
        FilterOperator::DoesNotMatchRegex => "not regex",
        FilterOperator::Equal => "equals",
        FilterOperator::NotEqual => "not equal",
        FilterOperator::InList => "in list",
        FilterOperator::NotInList => "not in list",
        FilterOperator::GreaterThan => "greater than",
        FilterOperator::GreaterOrEqual => "at least",
        FilterOperator::LessThan => "less than",
        FilterOperator::LessOrEqual => "at most",
        FilterOperator::Between => "between",
        FilterOperator::NotBetween => "not between",
        FilterOperator::IsEmpty => "is empty",
        FilterOperator::IsNotEmpty => "not empty",
        FilterOperator::IsTrue => "is true",
        FilterOperator::IsFalse => "is false",
        FilterOperator::JsonContains => "has JSON value",
        FilterOperator::JsonDoesNotContain => "lacks JSON value",
        FilterOperator::HasJsonPath => "has JSON path",
        FilterOperator::DoesNotHaveJsonPath => "lacks JSON path",
        FilterOperator::IsNull => "is null",
        FilterOperator::IsNotNull => "not null",
    }
}

pub(super) fn target_at(grid: &GridState, row: usize, column: usize) -> Option<CellTarget> {
    let metadata = grid.columns.get(column)?;
    let raw = grid.raw_cell_value(row, column);
    let value = if grid.cell_is_truncated(row, column) {
        CellValue::Truncated
    } else if grid
        .rows
        .get(row)?
        .nulls
        .get(column)
        .copied()
        .unwrap_or(false)
    {
        CellValue::Null
    } else {
        CellValue::Complete(raw?.to_owned())
    };
    Some(CellTarget {
        table_key: grid.table_key.clone(),
        schema_generation: grid.schema_generation?,
        source_row: row,
        schema_column: column,
        column_identity: metadata.id.clone(),
        column_name: metadata.name.clone(),
        data_type: metadata.data_type.clone(),
        value,
    })
}

/// Backward-compatible menu for callers with no FK metadata seam.
pub(super) fn actions_for_target(target: &CellTarget) -> Vec<CellMenuIntent> {
    actions_for_target_with_related(target, None)
}

/// Adds the one-hop jump only when the column has an unambiguous FK and the
/// cell carries (or can resolve) a complete value. NULL cells fall back to the
/// existing menu; truncated previews are included because the host resolves the
/// full value before any action runs.
pub(super) fn actions_for_target_with_related(
    target: &CellTarget,
    related: Option<&RelatedTable>,
) -> Vec<CellMenuIntent> {
    let mut actions = vec![CellMenuIntent::Open];
    if related.is_some() && !matches!(target.value, CellValue::Null) {
        actions.push(CellMenuIntent::OpenRelatedRow);
    }
    match target.value {
        CellValue::Null => {
            actions.push(CellMenuIntent::Filter(FilterOperator::IsNull));
            actions.push(CellMenuIntent::Filter(FilterOperator::IsNotNull));
        }
        CellValue::Complete(_) | CellValue::Truncated => {
            let column = TableColumnRecord {
                name: target.column_name.clone(),
                data_type: target.data_type.clone(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            };
            actions.extend(
                available_operators(Some(&column))
                    .into_iter()
                    .filter(|operator| {
                        operator.requires_value() && !operator.requires_second_value()
                    })
                    .map(CellMenuIntent::Filter),
            );
        }
    }
    actions.extend([
        CellMenuIntent::AddToScratchpad,
        CellMenuIntent::CopyFilterClause,
    ]);
    if !matches!(&target.value, CellValue::Null) && is_timestamp_type(&target.data_type) {
        actions.push(CellMenuIntent::CopyLocalIso);
    }
    actions.push(CellMenuIntent::CopyValue);
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_is_available_for_complete_null_and_truncated_cells() {
        for value in [
            CellValue::Null,
            CellValue::Complete("value".into()),
            CellValue::Truncated,
        ] {
            let target = CellTarget {
                table_key: "table".into(),
                schema_generation: 1,
                source_row: 0,
                schema_column: 0,
                column_identity: "column".into(),
                column_name: "value".into(),
                data_type: "TEXT".into(),
                value,
            };
            assert!(actions_for_target(&target).contains(&CellMenuIntent::Open));
        }
    }

    fn related() -> RelatedTable {
        RelatedTable {
            table: "customers".into(),
            column: "id".into(),
        }
    }

    #[test]
    fn related_row_action_is_available_only_for_fk_columns_with_values() {
        let mut target = CellTarget {
            table_key: "table".into(),
            schema_generation: 1,
            source_row: 0,
            schema_column: 0,
            column_identity: "column".into(),
            column_name: "customer_id".into(),
            data_type: "BIGINT".into(),
            value: CellValue::Complete("42".into()),
        };
        assert!(!actions_for_target(&target).contains(&CellMenuIntent::OpenRelatedRow));
        let with_fk = actions_for_target_with_related(&target, Some(&related()));
        assert_eq!(
            with_fk
                .iter()
                .filter(|action| **action == CellMenuIntent::OpenRelatedRow)
                .count(),
            1,
            "one hop only: a single jump action"
        );
        assert!(with_fk.contains(&CellMenuIntent::Filter(FilterOperator::Equal)));
        target.value = CellValue::Null;
        assert!(!actions_for_target_with_related(&target, Some(&related()))
            .contains(&CellMenuIntent::OpenRelatedRow));
        target.value = CellValue::Truncated;
        assert!(actions_for_target_with_related(&target, Some(&related()))
            .contains(&CellMenuIntent::OpenRelatedRow));
    }

    #[test]
    fn related_row_action_label_is_stable() {
        assert_eq!(
            CellMenuIntent::OpenRelatedRow.label(),
            "Open referenced row"
        );
    }
}
