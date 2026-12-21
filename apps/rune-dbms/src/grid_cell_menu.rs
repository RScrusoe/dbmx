//! Typed exact-cell intents for Rune grid context menus.
//!
//! Menu callbacks only describe a bounded page target and requested action.
//! The host remains responsible for clipboard access, full-value reads,
//! filter mutation, timestamp conversion, and scratchpad state.

use super::{is_timestamp_type, GridState, TypedExportFormat};
use crate::filter_editor::{available_operators, FilterOperator};
use my_dbms_ffi::TableColumnRecord;
use std::cell::Cell;

thread_local! {
    /// Set by the host's FK seam, which the grid calls on every cell-menu
    /// build. It carries the active route to this menu builder without changing
    /// the grid's generic API.
    static SQL_RESULT_MENU: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn set_sql_result_menu(is_sql_result: bool) {
    SQL_RESULT_MENU.with(|flag| flag.set(is_sql_result));
}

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
    InspectRow,
    OpenRelatedRow,
    DeleteRow(usize),
    CopyRowAs(TypedExportFormat),
}

impl CellMenuIntent {
    pub fn label(self) -> String {
        match self {
            Self::CopyValue => "Copy value".into(),
            Self::Filter(FilterOperator::IsNull) => "Filter is null".into(),
            Self::Filter(FilterOperator::IsNotNull) => "Filter is not null".into(),
            Self::Filter(FilterOperator::Equal) => "Filter = value".into(),
            Self::Filter(FilterOperator::NotEqual) => "Filter ≠ value".into(),
            Self::Filter(operator) => format!("Filter: {}", compact_operator_label(operator)),
            Self::CopyFilterClause => "Copy as filter clause".into(),
            Self::AddToScratchpad => "Add to scratchpad".into(),
            Self::CopyLocalIso => "Copy as local ISO".into(),
            Self::Open => "Open in cell editor".into(),
            Self::InspectRow => "Inspect row".into(),
            Self::OpenRelatedRow => "Open referenced row".into(),
            Self::DeleteRow(1) => "Delete Row".into(),
            Self::DeleteRow(count) => format!("Delete {count} Rows"),
            Self::CopyRowAs(format) => format!("Copy row as {}", format_label(format)),
        }
    }

    /// The chord the menu shows beside this item, if it has one. Copy value
    /// deliberately has none: Cmd-C belongs to the grid's row copy, and a
    /// menu hint must not promise a different payload.
    pub fn shortcut(self) -> Option<&'static str> {
        match self {
            Self::InspectRow => Some("Space"),
            _ => None,
        }
    }
}

/// How the flat intent list is grouped into the cell menu. The top level stays
/// short: the primary copy/filter actions, the two primary filters, Open and
/// Inspect, and a More submenu that keeps every other action reachable.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CellMenuLayout {
    pub copy_value: bool,
    pub primary_filter: Option<FilterOperator>,
    pub secondary_filter: Option<FilterOperator>,
    pub filter_overflow: Vec<FilterOperator>,
    pub open: bool,
    pub inspect: bool,
    pub more: Vec<CellMenuIntent>,
}

impl CellMenuLayout {
    /// Every filter variant the menu offers, primary ones first.
    pub fn filters(&self) -> impl Iterator<Item = FilterOperator> + '_ {
        self.primary_filter
            .into_iter()
            .chain(self.secondary_filter)
            .chain(self.filter_overflow.iter().copied())
    }
}

pub fn layout(actions: &[CellMenuIntent]) -> CellMenuLayout {
    let mut filters = Vec::new();
    let mut rest = Vec::new();
    for action in actions {
        match action {
            CellMenuIntent::Filter(operator) => filters.push(*operator),
            other => rest.push(other.clone()),
        }
    }
    let primary_filter = [FilterOperator::Equal, FilterOperator::IsNull]
        .into_iter()
        .find(|operator| filters.contains(operator))
        .or_else(|| filters.first().copied());
    let secondary_filter = [FilterOperator::NotEqual, FilterOperator::IsNotNull]
        .into_iter()
        .find(|operator| filters.contains(operator) && Some(*operator) != primary_filter)
        .or_else(|| {
            filters
                .iter()
                .copied()
                .find(|operator| Some(*operator) != primary_filter)
        });
    let filter_overflow = filters
        .into_iter()
        .filter(|operator| Some(*operator) != primary_filter && Some(*operator) != secondary_filter)
        .collect();
    let mut layout = CellMenuLayout {
        copy_value: rest.contains(&CellMenuIntent::CopyValue),
        primary_filter,
        secondary_filter,
        filter_overflow,
        open: rest.contains(&CellMenuIntent::Open),
        inspect: rest.contains(&CellMenuIntent::InspectRow),
        more: Vec::new(),
    };
    layout.more = rest
        .into_iter()
        .filter(|action| {
            !matches!(
                action,
                CellMenuIntent::CopyValue | CellMenuIntent::Open | CellMenuIntent::InspectRow
            )
        })
        .collect();
    layout
}

/// Short names for the row-copy submenu entries.
pub(crate) fn format_label(format: TypedExportFormat) -> &'static str {
    match format {
        TypedExportFormat::Csv => "CSV",
        TypedExportFormat::Json => "JSON",
        TypedExportFormat::JsonLines => "JSON Lines",
        TypedExportFormat::InsertSql => "SQL INSERT",
        TypedExportFormat::Markdown => "Markdown",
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
pub(crate) fn actions_for_target_with_related(
    target: &CellTarget,
    related: Option<&RelatedTable>,
) -> Vec<CellMenuIntent> {
    let mut actions = vec![CellMenuIntent::Open, CellMenuIntent::InspectRow];
    let sql_result = SQL_RESULT_MENU.with(Cell::get);
    if !sql_result && related.is_some() && !matches!(target.value, CellValue::Null) {
        actions.push(CellMenuIntent::OpenRelatedRow);
    }
    if !sql_result {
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
        set_sql_result_menu(true);
        let sql_actions = actions_for_target_with_related(&target, Some(&related()));
        set_sql_result_menu(false);
        assert!(!sql_actions.contains(&CellMenuIntent::OpenRelatedRow));
        assert!(!sql_actions
            .iter()
            .any(|action| matches!(action, CellMenuIntent::Filter(_))));
        assert!(sql_actions.contains(&CellMenuIntent::CopyFilterClause));
    }

    #[test]
    fn sql_result_menu_omits_guaranteed_failures_and_keeps_the_filter_handoff() {
        for value in [
            CellValue::Null,
            CellValue::Complete("42".into()),
            CellValue::Truncated,
        ] {
            let target = CellTarget {
                table_key: "query:p:d:1".into(),
                schema_generation: 1,
                source_row: 0,
                schema_column: 0,
                column_identity: "column".into(),
                column_name: "customer_id".into(),
                data_type: "BIGINT".into(),
                value: value.clone(),
            };
            set_sql_result_menu(true);
            let sql = actions_for_target_with_related(&target, Some(&related()));
            set_sql_result_menu(false);
            assert!(
                !sql.iter()
                    .any(|action| matches!(action, CellMenuIntent::Filter(_))),
                "SQL results have no browse filters to apply"
            );
            assert!(!sql.contains(&CellMenuIntent::OpenRelatedRow));
            assert!(sql.contains(&CellMenuIntent::CopyFilterClause));
            let browse = actions_for_target_with_related(&target, Some(&related()));
            assert!(browse
                .iter()
                .any(|action| matches!(action, CellMenuIntent::Filter(_))));
            if !matches!(value, CellValue::Null) {
                assert!(browse.contains(&CellMenuIntent::OpenRelatedRow));
            }
        }
    }

    #[test]
    fn copy_value_does_not_advertise_cmd_c_which_copies_rows() {
        assert_eq!(CellMenuIntent::CopyValue.shortcut(), None);
        assert_eq!(CellMenuIntent::InspectRow.shortcut(), Some("Space"));
        let target = CellTarget {
            table_key: "table".into(),
            schema_generation: 1,
            source_row: 0,
            schema_column: 0,
            column_identity: "column".into(),
            column_name: "value".into(),
            data_type: "TEXT".into(),
            value: CellValue::Complete("cell".into()),
        };
        assert!(layout(&actions_for_target(&target)).copy_value);
    }

    #[test]
    fn related_row_action_label_is_stable() {
        assert_eq!(
            CellMenuIntent::OpenRelatedRow.label(),
            "Open referenced row"
        );
    }

    #[test]
    fn every_previous_action_is_reachable_from_the_grouped_menu() {
        let target = CellTarget {
            table_key: "table".into(),
            schema_generation: 1,
            source_row: 0,
            schema_column: 0,
            column_identity: "column".into(),
            column_name: "event".into(),
            data_type: "VARCHAR(128)".into(),
            value: CellValue::Complete("invoice.created".into()),
        };
        let actions = actions_for_target_with_related(&target, Some(&related()));
        assert!(actions.len() > 3, "fixture has several filter variants");
        let layout = layout(&actions);

        let filters: Vec<_> = layout.filters().collect();
        assert_eq!(
            filters
                .iter()
                .filter(|op| **op == FilterOperator::Equal)
                .count(),
            1
        );
        assert_eq!(
            filters
                .iter()
                .filter(|op| **op == FilterOperator::NotEqual)
                .count(),
            1
        );
        for action in &actions {
            let reachable = match action {
                CellMenuIntent::Filter(operator) => filters.contains(operator),
                CellMenuIntent::CopyValue => layout.copy_value,
                CellMenuIntent::Open => layout.open,
                CellMenuIntent::InspectRow => layout.inspect,
                other => layout.more.contains(other),
            };
            assert!(reachable, "{action:?} must stay reachable");
        }
        // The primary pair is not repeated inside the overflow submenu.
        assert!(!layout.filter_overflow.contains(&FilterOperator::Equal));
        assert!(!layout.filter_overflow.contains(&FilterOperator::NotEqual));
    }

    #[test]
    fn null_cell_promotes_is_null_and_is_not_null() {
        let target = CellTarget {
            table_key: "table".into(),
            schema_generation: 1,
            source_row: 0,
            schema_column: 0,
            column_identity: "column".into(),
            column_name: "note".into(),
            data_type: "TEXT".into(),
            value: CellValue::Null,
        };
        let layout = layout(&actions_for_target(&target));
        assert_eq!(layout.primary_filter, Some(FilterOperator::IsNull));
        assert_eq!(layout.secondary_filter, Some(FilterOperator::IsNotNull));
        assert!(layout.filter_overflow.is_empty());
    }
}
