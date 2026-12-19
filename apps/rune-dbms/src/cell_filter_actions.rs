//! Pure, host-safe requests for cell context-menu filter actions.
//!
//! This module deliberately accepts only canonical cell values. A bounded grid
//! preview is represented as `Truncated` and cannot be converted to a filter
//! value or SQL clause; resolving it is an explicit host concern.

use crate::filter_editor::{available_operators as filter_editor_operators, FilterOperator};
use my_dbms_ffi::{TableColumnRecord, TableFilterInput};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CanonicalCellValue {
    Null,
    Complete(String),
    Truncated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellFilterActionError {
    NeedsFullValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellFilterRowAction {
    column: String,
    operator: FilterOperator,
    value: String,
}

impl CellFilterRowAction {
    #[cfg(test)]
    pub fn column(&self) -> &str {
        &self.column
    }

    #[cfg(test)]
    pub fn operator(&self) -> FilterOperator {
        self.operator
    }

    #[cfg(test)]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Convert this append-only request to the existing engine filter shape.
    pub fn into_filter_input(self) -> TableFilterInput {
        TableFilterInput {
            column: self.column,
            operator: self.operator.to_ffi(),
            value: self.operator.requires_value().then_some(self.value),
            second_value: None,
        }
    }
}

#[cfg(test)]
pub fn available_operators(column: Option<&TableColumnRecord>) -> Vec<FilterOperator> {
    filter_editor_operators(column)
}

/// Operators shown for a non-NULL cell. Match Swift's `requiresValue &&
/// !requiresSecondValue` filtering, preserving the source operator ordering.
#[cfg(test)]
pub fn cell_value_operators(column: Option<&TableColumnRecord>) -> Vec<FilterOperator> {
    filter_editor_operators(column)
        .into_iter()
        .filter(|operator| operator.requires_value() && !operator.requires_second_value())
        .collect()
}

#[cfg(test)]
pub fn default_operator(column: Option<&TableColumnRecord>) -> FilterOperator {
    let operators = filter_editor_operators(column);
    if operators.contains(&FilterOperator::Equal) {
        FilterOperator::Equal
    } else {
        operators.first().copied().unwrap_or(FilterOperator::Equal)
    }
}

/// Build a filter-row append request. Dedicated no-value operators ignore the
/// cell value, as in Swift. For value operators, only complete non-NULL values
/// produce a request; truncated previews return `NeedsFullValue`.
pub fn filter_row(
    column: Option<&TableColumnRecord>,
    operator: FilterOperator,
    cell_value: &CanonicalCellValue,
) -> Result<Option<CellFilterRowAction>, CellFilterActionError> {
    let Some(column) = column else {
        return Ok(None);
    };
    if !filter_editor_operators(Some(column)).contains(&operator) {
        return Ok(None);
    }
    if !operator.requires_value() {
        return Ok(Some(CellFilterRowAction {
            column: column.name.clone(),
            operator,
            value: String::new(),
        }));
    }
    match cell_value {
        CanonicalCellValue::Null => Ok(None),
        CanonicalCellValue::Complete(value) => Ok(Some(CellFilterRowAction {
            column: column.name.clone(),
            operator,
            value: value.clone(),
        })),
        CanonicalCellValue::Truncated => Err(CellFilterActionError::NeedsFullValue),
    }
}

/// Return a ready-to-paste MySQL clause. SQL NULL is distinct from the literal
/// string `"NULL"`; truncated previews are never accepted as canonical data.
pub fn sql_clause(
    column_name: &str,
    cell_value: &CanonicalCellValue,
) -> Result<String, CellFilterActionError> {
    match cell_value {
        CanonicalCellValue::Null => Ok(format!("{} IS NULL", quoted_identifier(column_name))),
        CanonicalCellValue::Complete(value) => Ok(format!(
            "{} = {}",
            quoted_identifier(column_name),
            sql_literal(value)
        )),
        CanonicalCellValue::Truncated => Err(CellFilterActionError::NeedsFullValue),
    }
}

pub fn quoted_identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

impl FilterOperator {
    fn to_ffi(self) -> my_dbms_ffi::TableFilterOperator {
        use my_dbms_ffi::TableFilterOperator as F;
        use FilterOperator as O;
        match self {
            O::Contains => F::Contains,
            O::DoesNotContain => F::DoesNotContain,
            O::StartsWith => F::StartsWith,
            O::DoesNotStartWith => F::DoesNotStartWith,
            O::EndsWith => F::EndsWith,
            O::DoesNotEndWith => F::DoesNotEndWith,
            O::MatchesRegex => F::MatchesRegex,
            O::DoesNotMatchRegex => F::DoesNotMatchRegex,
            O::Equal => F::Equal,
            O::NotEqual => F::NotEqual,
            O::InList => F::In,
            O::NotInList => F::NotIn,
            O::GreaterThan => F::GreaterThan,
            O::GreaterOrEqual => F::GreaterOrEqual,
            O::LessThan => F::LessThan,
            O::LessOrEqual => F::LessOrEqual,
            O::Between => F::Between,
            O::NotBetween => F::NotBetween,
            O::IsEmpty => F::IsEmpty,
            O::IsNotEmpty => F::IsNotEmpty,
            O::IsTrue => F::IsTrue,
            O::IsFalse => F::IsFalse,
            O::JsonContains => F::JsonContains,
            O::JsonDoesNotContain => F::JsonDoesNotContain,
            O::HasJsonPath => F::HasJsonPath,
            O::DoesNotHaveJsonPath => F::DoesNotHaveJsonPath,
            O::IsNull => F::IsNull,
            O::IsNotNull => F::IsNotNull,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, data_type: &str, nullable: bool) -> TableColumnRecord {
        TableColumnRecord {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            column_key: String::new(),
            is_auto_increment: false,
        }
    }

    #[test]
    fn swift_golden_operator_matrix_and_nullability() {
        use FilterOperator::*;
        let text = vec![
            Contains,
            DoesNotContain,
            StartsWith,
            DoesNotStartWith,
            EndsWith,
            DoesNotEndWith,
            Equal,
            NotEqual,
            InList,
            NotInList,
            MatchesRegex,
            DoesNotMatchRegex,
            IsEmpty,
            IsNotEmpty,
            IsNull,
            IsNotNull,
        ];
        let ordered = vec![
            Equal,
            NotEqual,
            InList,
            NotInList,
            GreaterThan,
            GreaterOrEqual,
            LessThan,
            LessOrEqual,
            Between,
            NotBetween,
            IsNull,
            IsNotNull,
        ];
        assert_eq!(
            available_operators(Some(&col("n", "varchar(255)", true))),
            text.clone()
        );
        for ty in ["decimal(10,2)", "datetime(6)", "bigint unsigned", "year"] {
            assert_eq!(
                available_operators(Some(&col("n", ty, true))),
                ordered,
                "{ty}"
            );
        }
        assert_eq!(
            available_operators(Some(&col("b", "tinyint(1)", true))),
            vec![IsTrue, IsFalse, Equal, NotEqual, IsNull, IsNotNull]
        );
        assert_eq!(
            available_operators(Some(&col("j", "json", true))),
            vec![
                text.clone(),
                vec![
                    JsonContains,
                    JsonDoesNotContain,
                    HasJsonPath,
                    DoesNotHaveJsonPath
                ]
            ]
            .concat()
        );
        assert_eq!(
            available_operators(Some(&col("b", "longblob", true))),
            vec![Equal, NotEqual, InList, NotInList, IsNull, IsNotNull]
        );
        assert_eq!(
            available_operators(None),
            vec![Equal, NotEqual, InList, NotInList, IsNull, IsNotNull]
        );
        assert_eq!(
            available_operators(Some(&col("n", "text", false))),
            text_without_nulls()
        );
    }

    fn text_without_nulls() -> Vec<FilterOperator> {
        use FilterOperator::*;
        vec![
            Contains,
            DoesNotContain,
            StartsWith,
            DoesNotStartWith,
            EndsWith,
            DoesNotEndWith,
            Equal,
            NotEqual,
            InList,
            NotInList,
            MatchesRegex,
            DoesNotMatchRegex,
            IsEmpty,
            IsNotEmpty,
        ]
    }

    #[test]
    fn value_menu_and_defaults_match_swift() {
        use FilterOperator::*;
        let text_values = cell_value_operators(Some(&col("s", "varchar", true)));
        assert_eq!(
            text_values,
            vec![
                Contains,
                DoesNotContain,
                StartsWith,
                DoesNotStartWith,
                EndsWith,
                DoesNotEndWith,
                Equal,
                NotEqual,
                InList,
                NotInList,
                MatchesRegex,
                DoesNotMatchRegex
            ]
        );
        assert_eq!(
            cell_value_operators(Some(&col("n", "decimal", true))),
            vec![
                Equal,
                NotEqual,
                InList,
                NotInList,
                GreaterThan,
                GreaterOrEqual,
                LessThan,
                LessOrEqual
            ]
        );
        assert_eq!(default_operator(Some(&col("s", "text", true))), Equal);
        assert_eq!(default_operator(None), Equal);
    }

    #[test]
    fn null_literal_null_and_truncated_transitions_are_distinct() {
        let c = col("status", "varchar", true);
        let null_action = filter_row(Some(&c), FilterOperator::IsNull, &CanonicalCellValue::Null)
            .unwrap()
            .unwrap();
        assert_eq!(null_action.column(), "status");
        assert_eq!(null_action.operator(), FilterOperator::IsNull);
        assert_eq!(null_action.value(), "");
        assert_eq!(null_action.clone().into_filter_input().value, None);
        let literal = filter_row(
            Some(&c),
            FilterOperator::Equal,
            &CanonicalCellValue::Complete("NULL".into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(literal.value(), "NULL");
        let literal_input = literal.into_filter_input();
        assert_eq!(
            literal_input.operator,
            my_dbms_ffi::TableFilterOperator::Equal
        );
        assert_eq!(literal_input.value.as_deref(), Some("NULL"));
        assert_eq!(
            filter_row(Some(&c), FilterOperator::Equal, &CanonicalCellValue::Null).unwrap(),
            None
        );
        assert_eq!(
            filter_row(
                Some(&c),
                FilterOperator::Equal,
                &CanonicalCellValue::Truncated
            ),
            Err(CellFilterActionError::NeedsFullValue)
        );
        assert_eq!(
            filter_row(
                Some(&c),
                FilterOperator::IsNull,
                &CanonicalCellValue::Truncated
            )
            .unwrap()
            .unwrap()
            .value(),
            ""
        );
        assert_eq!(
            filter_row(None, FilterOperator::Equal, &CanonicalCellValue::Truncated).unwrap(),
            None
        );
    }

    #[test]
    fn sql_escaping_matches_swift_and_rejects_previews() {
        assert_eq!(
            sql_clause("status", &CanonicalCellValue::Complete("paid".into())).unwrap(),
            "`status` = 'paid'"
        );
        assert_eq!(
            sql_clause(
                "order`name",
                &CanonicalCellValue::Complete("it's a \"test\"\\path".into())
            )
            .unwrap(),
            "`order``name` = 'it''s a \"test\"\\\\path'"
        );
        assert_eq!(
            sql_clause("order", &CanonicalCellValue::Null).unwrap(),
            "`order` IS NULL"
        );
        assert_eq!(
            sql_clause("note", &CanonicalCellValue::Truncated),
            Err(CellFilterActionError::NeedsFullValue)
        );
    }
}
