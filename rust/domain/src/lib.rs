//! Core types and rules that are independent of storage, databases, and UI.

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "domain";

/// The application's allowed level of database access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessMode {
    ReadOnly,
    ReadWrite,
}

/// Transport security requested for a database connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TlsMode {
    Disabled,
    Preferred,
    Required,
}

/// Which database engine a connection profile talks to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionEngine {
    MySql,
    D1,
}

/// Direction for the one user-selected table sort.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// The deliberately small set of filters supported by bounded table browsing.
///
/// `Contains` always compares against a cast-to-text representation of the
/// column, since substring search only makes sense on text. Every ordered
/// comparison operator instead compares the column natively (see
/// `my_dbms_connectors::build_page_query`) so an index on that column can
/// still be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterOperator {
    Contains,
    DoesNotContain,
    StartsWith,
    DoesNotStartWith,
    EndsWith,
    DoesNotEndWith,
    MatchesRegex,
    DoesNotMatchRegex,
    Equal,
    NotEqual,
    In,
    NotIn,
    GreaterThan,
    GreaterOrEqual,
    LessThan,
    LessOrEqual,
    Between,
    NotBetween,
    IsEmpty,
    IsNotEmpty,
    IsTrue,
    IsFalse,
    JsonContains,
    JsonDoesNotContain,
    HasJsonPath,
    DoesNotHaveJsonPath,
    IsNull,
    IsNotNull,
}

/// A sort whose column is validated against the table metadata before use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableSort {
    pub column: String,
    pub direction: SortDirection,
}

/// A filter whose value is always bound as a query parameter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableFilter {
    pub column: String,
    pub operator: FilterOperator,
    pub value: Option<String>,
    /// The inclusive end for `Between` and `NotBetween`.
    pub second_value: Option<String>,
}

/// One bounded offset-page request.
///
/// `filters` are combined with AND. `sort` is the caller's explicit or
/// cached-preference sort; when it is `None`, the connector resolves a
/// default (see `my_dbms_connectors::build_page_query`) and reports what it
/// chose back on the resulting page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableBrowseRequest {
    pub offset: u64,
    pub page_size: u32,
    pub sort: Option<TableSort>,
    pub filters: Vec<TableFilter>,
    pub default_sort: Option<TableSort>,
}

/// One ordered primary-key value used to identify a row for a cell update.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrimaryKeyValue {
    pub column: String,
    pub value: String,
}

/// A bounded, parameterized update of one cell in one table row.
///
/// The primary-key values are kept in caller-provided order. The connector
/// validates that order against the table's primary-key definition before it
/// builds the `UPDATE` statement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellUpdateRequest {
    pub target_column: String,
    pub primary_key_values: Vec<PrimaryKeyValue>,
    /// `None` deliberately means SQL `NULL`, not an omitted update value.
    pub new_value: Option<String>,
}

/// One bounded read of a complete cell value for the focused value inspector.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellReadRequest {
    pub target_column: String,
    pub primary_key_values: Vec<PrimaryKeyValue>,
}

/// A bounded, parameterized delete of one or more table rows.
///
/// Each entry is one row's complete, ordered primary-key identity. The
/// connector validates every entry's column order against the table's
/// primary-key definition before it builds the `DELETE` statement.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowDeleteRequest {
    pub rows: Vec<Vec<PrimaryKeyValue>>,
}

/// One bounded ad-hoc query.
///
/// The SQL text is validated as a single statement before execution; read-only
/// profiles additionally restrict it to reads.
/// `row_limit` caps how many rows are decoded and returned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryRequest {
    pub sql: String,
    pub row_limit: u32,
}

/// One bounded request for a page of *complete* row values, paged forward by
/// primary key.
///
/// A complete-table export cannot reuse the browse page request: browse bounds
/// large `TEXT` / `JSON` / `BLOB` values with a `LEFT(…, 1025)` preview and
/// pages by `OFFSET`, which drops and repeats rows whenever the table is
/// written to while the export runs. Paging by primary key instead makes each
/// page a strict, restartable range of the key order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TableExportRequest {
    /// Exclusive lower bound: rows are read in primary-key order and only
    /// those strictly after this tuple are returned. `None` starts at the
    /// beginning of the table.
    pub after_primary_key: Option<Vec<PrimaryKeyValue>>,
    /// Byte offset used only when the table has no primary key to page by.
    /// Primary-key paging ignores it.
    pub offset: u64,
    pub page_size: u32,
}

/// Non-secret configuration for a `MySQL` connection.
///
/// Passwords deliberately have no `Debug` implementation so logging the
/// configuration cannot reveal credentials accidentally.
#[derive(Clone, Eq, PartialEq)]
pub struct ConnectionConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub access_mode: AccessMode,
    pub tls_mode: TlsMode,
    /// Seconds to wait for the initial connection before giving up. `None`
    /// keeps the connector's built-in default.
    pub connect_timeout_secs: Option<u32>,
    /// Seconds to wait for a page/general query before giving up. `None`
    /// keeps the connector's built-in default.
    pub query_timeout_secs: Option<u32>,
}

impl core::fmt::Debug for ConnectionConfig {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ConnectionConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .field("connect_timeout_secs", &self.connect_timeout_secs)
            .field("query_timeout_secs", &self.query_timeout_secs)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{AccessMode, ConnectionConfig, FilterOperator, TlsMode, COMPONENT_NAME};

    #[test]
    fn component_name_is_stable() {
        assert_eq!(COMPONENT_NAME, "domain");
    }

    fn filter_operator_label(operator: FilterOperator) -> &'static str {
        match operator {
            FilterOperator::Contains => "contains",
            FilterOperator::DoesNotContain => "does_not_contain",
            FilterOperator::StartsWith => "starts_with",
            FilterOperator::DoesNotStartWith => "does_not_start_with",
            FilterOperator::EndsWith => "ends_with",
            FilterOperator::DoesNotEndWith => "does_not_end_with",
            FilterOperator::MatchesRegex => "matches_regex",
            FilterOperator::DoesNotMatchRegex => "does_not_match_regex",
            FilterOperator::Equal => "equal",
            FilterOperator::NotEqual => "not_equal",
            FilterOperator::In => "in",
            FilterOperator::NotIn => "not_in",
            FilterOperator::GreaterThan => "greater_than",
            FilterOperator::GreaterOrEqual => "greater_or_equal",
            FilterOperator::LessThan => "less_than",
            FilterOperator::LessOrEqual => "less_or_equal",
            FilterOperator::Between => "between",
            FilterOperator::NotBetween => "not_between",
            FilterOperator::IsEmpty => "is_empty",
            FilterOperator::IsNotEmpty => "is_not_empty",
            FilterOperator::IsTrue => "is_true",
            FilterOperator::IsFalse => "is_false",
            FilterOperator::JsonContains => "json_contains",
            FilterOperator::JsonDoesNotContain => "json_does_not_contain",
            FilterOperator::HasJsonPath => "has_json_path",
            FilterOperator::DoesNotHaveJsonPath => "does_not_have_json_path",
            FilterOperator::IsNull => "is_null",
            FilterOperator::IsNotNull => "is_not_null",
        }
    }

    #[test]
    fn filter_operator_variant_set_is_compile_pinned() {
        let expected = [
            (FilterOperator::Contains, "contains"),
            (FilterOperator::DoesNotContain, "does_not_contain"),
            (FilterOperator::StartsWith, "starts_with"),
            (FilterOperator::DoesNotStartWith, "does_not_start_with"),
            (FilterOperator::EndsWith, "ends_with"),
            (FilterOperator::DoesNotEndWith, "does_not_end_with"),
            (FilterOperator::MatchesRegex, "matches_regex"),
            (FilterOperator::DoesNotMatchRegex, "does_not_match_regex"),
            (FilterOperator::Equal, "equal"),
            (FilterOperator::NotEqual, "not_equal"),
            (FilterOperator::In, "in"),
            (FilterOperator::NotIn, "not_in"),
            (FilterOperator::GreaterThan, "greater_than"),
            (FilterOperator::GreaterOrEqual, "greater_or_equal"),
            (FilterOperator::LessThan, "less_than"),
            (FilterOperator::LessOrEqual, "less_or_equal"),
            (FilterOperator::Between, "between"),
            (FilterOperator::NotBetween, "not_between"),
            (FilterOperator::IsEmpty, "is_empty"),
            (FilterOperator::IsNotEmpty, "is_not_empty"),
            (FilterOperator::IsTrue, "is_true"),
            (FilterOperator::IsFalse, "is_false"),
            (FilterOperator::JsonContains, "json_contains"),
            (FilterOperator::JsonDoesNotContain, "json_does_not_contain"),
            (FilterOperator::HasJsonPath, "has_json_path"),
            (
                FilterOperator::DoesNotHaveJsonPath,
                "does_not_have_json_path",
            ),
            (FilterOperator::IsNull, "is_null"),
            (FilterOperator::IsNotNull, "is_not_null"),
        ];
        for (operator, label) in expected {
            assert_eq!(filter_operator_label(operator), label);
        }
    }

    #[test]
    fn connection_config_debug_redacts_password() {
        let config = ConnectionConfig {
            host: "db.internal".to_owned(),
            port: 3306,
            username: "svc".to_owned(),
            password: "s3cret-pw".to_owned(),
            access_mode: AccessMode::ReadOnly,
            tls_mode: TlsMode::Required,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        };
        let rendered = format!("{config:?}");
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("s3cret-pw"));
    }
}
