//! Bounded, read-only `MySQL` explorer operations.

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use my_dbms_domain::{
    ConnectionConfig, FilterOperator, SortDirection, TableBrowseRequest, TableSort, TlsMode,
};
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlRow, MySqlSslMode},
    Row,
};
use thiserror::Error;

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "connectors";

/// Catalog results are bounded in memory, while remaining large enough for the
/// multi-tenant clusters this application is designed to inspect.
pub const MAX_LIST_RESULTS: u32 = 5_000;
const MAX_PAGE_ROWS: u32 = 500;
const ALLOWED_PAGE_ROWS: [u32; 4] = [25, 50, 100, 200];
const MAX_PREVIEW_CHARACTERS: u32 = 1_024;
const MAX_FILTER_CHARACTERS: usize = 4_096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// A database name exposed in the explorer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DatabaseName(pub String);

/// A table name exposed in the explorer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableName(pub String);

/// One bounded catalog result. `has_more` tells the caller that the UI should
/// refine its search instead of silently presenting an incomplete catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogPage<T> {
    pub items: Vec<T>,
    pub has_more: bool,
}

/// A `MySQL` column's useful descriptive fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColumnDescription {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub column_key: String,
}

/// A bounded page suitable for the grid preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TablePage {
    pub columns: Vec<ColumnDescription>,
    pub rows: Vec<Vec<Option<String>>>,
    pub offset: u64,
    pub page_size: u32,
    pub has_more: bool,
    pub metrics: TableLoadMetrics,
    /// The sort actually applied: the caller's explicit sort, the caller's
    /// default-sort-rule fallback, a detected heuristic timestamp sort, or
    /// `None` when nothing matched and only deterministic tie-breaking applies.
    pub effective_sort: Option<TableSort>,
}

/// Content-free timings for one bounded table load.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TableLoadMetrics {
    pub connection_acquire_ms: u64,
    pub metadata_ms: u64,
    pub query_decode_ms: u64,
    /// Internal contract counters; the FFI intentionally does not expose them.
    pub metadata_query_count: u8,
    pub data_query_count: u8,
}

/// Errors intentionally omit connection strings, credentials, and server text.
#[derive(Debug, Error, Eq, PartialEq)]
pub enum ConnectorError {
    #[error("{kind} identifier is invalid")]
    InvalidIdentifier { kind: &'static str },
    #[error("requested {kind} exceeds the maximum of {maximum}")]
    BoundExceeded { kind: &'static str, maximum: u32 },
    #[error("table browse request is invalid")]
    InvalidBrowseRequest,
    #[error("database operation failed: {operation}")]
    DatabaseOperation { operation: &'static str },
    #[error("database operation timed out: {operation}")]
    OperationTimedOut { operation: &'static str },
    #[error("table has no visible columns")]
    TableHasNoColumns,
}

/// Minimal explorer interface, allowing callers to inject a fake in tests.
#[allow(async_fn_in_trait)]
pub trait DatabaseExplorer {
    /// Performs a bounded connection check.
    async fn test_connection(&self) -> Result<(), ConnectorError>;
    /// Lists at most `limit` databases, optionally filtered by a name fragment.
    async fn list_databases(
        &self,
        search: Option<&str>,
        limit: u32,
    ) -> Result<CatalogPage<DatabaseName>, ConnectorError>;
    /// Resolves an exact database name independently of any catalog page.
    async fn resolve_database(
        &self,
        database: &str,
    ) -> Result<Option<DatabaseName>, ConnectorError>;
    /// Lists tables for exactly one database.
    async fn list_tables(&self, database: &str) -> Result<CatalogPage<TableName>, ConnectorError>;
    /// Fetches columns for exactly one table.
    async fn describe_table(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<ColumnDescription>, ConnectorError>;
    /// Fetches one bounded, optionally sorted and filtered display page.
    async fn fetch_page(
        &self,
        database: &str,
        table: &str,
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError>;
}

/// SQLx-backed `MySQL` 8 explorer. Dropping its futures cancels pending work.
#[derive(Clone)]
pub struct MySqlExplorer {
    pool: MySqlPool,
}

impl MySqlExplorer {
    /// Opens a small, timeout-bound pool.
    ///
    /// # Errors
    ///
    /// Returns a stable error when validation, timeout, or connection fails.
    pub async fn connect(config: &ConnectionConfig) -> Result<Self, ConnectorError> {
        if config.host.trim().is_empty() {
            return Err(ConnectorError::InvalidIdentifier { kind: "host" });
        }

        let options = MySqlConnectOptions::new()
            .host(&config.host)
            .port(config.port)
            .username(&config.username)
            .password(&config.password)
            .ssl_mode(to_sqlx_tls_mode(config.tls_mode));
        let pool_options = MySqlPoolOptions::new()
            .max_connections(2)
            .min_connections(0)
            .acquire_timeout(ACQUIRE_TIMEOUT);
        let pool = tokio::time::timeout(CONNECT_TIMEOUT, pool_options.connect_with(options))
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "connect",
            })?
            .map_err(|_| ConnectorError::DatabaseOperation {
                operation: "connect",
            })?;
        Ok(Self { pool })
    }

    /// Builds an explorer around a test-controlled pool.
    #[must_use]
    pub fn from_pool(pool: MySqlPool) -> Self {
        Self { pool }
    }
}

impl DatabaseExplorer for MySqlExplorer {
    async fn test_connection(&self) -> Result<(), ConnectorError> {
        tokio::time::timeout(
            QUERY_TIMEOUT,
            sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "test connection",
        })?
        .map(|_| ())
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "test connection",
        })
    }

    async fn list_databases(
        &self,
        search: Option<&str>,
        limit: u32,
    ) -> Result<CatalogPage<DatabaseName>, ConnectorError> {
        validate_bound("database result limit", limit, MAX_LIST_RESULTS)?;
        let fetch_limit = limit.saturating_add(1);
        let names = if let Some(search) = search.filter(|value| !value.is_empty()) {
            sqlx::query_scalar::<_, String>(
                "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 WHERE schema_name LIKE CONCAT('%', ?, '%') \
                 ORDER BY schema_name LIMIT ?",
            )
            .bind(search)
            .bind(i64::from(fetch_limit))
            .fetch_all(&self.pool)
        } else {
            sqlx::query_scalar::<_, String>(
                "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 ORDER BY schema_name LIMIT ?",
            )
            .bind(i64::from(fetch_limit))
            .fetch_all(&self.pool)
        };
        let mut names = tokio::time::timeout(QUERY_TIMEOUT, names)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "list databases",
            })?
            .map_err(|_| ConnectorError::DatabaseOperation {
                operation: "list databases",
            })?;
        let has_more = names.len() > limit as usize;
        names.truncate(limit as usize);
        Ok(CatalogPage {
            items: names.into_iter().map(DatabaseName).collect(),
            has_more,
        })
    }

    async fn resolve_database(
        &self,
        database: &str,
    ) -> Result<Option<DatabaseName>, ConnectorError> {
        validate_identifier(database, "database")?;
        tokio::time::timeout(
            QUERY_TIMEOUT,
            sqlx::query_scalar::<_, String>(
                "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 WHERE schema_name = ? LIMIT 1",
            )
            .bind(database)
            .fetch_optional(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "resolve database",
        })?
        .map(|name| name.map(DatabaseName))
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "resolve database",
        })
    }

    async fn list_tables(&self, database: &str) -> Result<CatalogPage<TableName>, ConnectorError> {
        validate_identifier(database, "database")?;
        let mut tables = tokio::time::timeout(
            QUERY_TIMEOUT,
            sqlx::query_scalar::<_, String>(
                "SELECT CAST(table_name AS CHAR) FROM information_schema.tables \
                 WHERE table_schema = ? AND table_type = 'BASE TABLE' \
                 ORDER BY table_name LIMIT ?",
            )
            .bind(database)
            .bind(i64::from(MAX_LIST_RESULTS.saturating_add(1)))
            .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "list tables",
        })?
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "list tables",
        })?;
        let has_more = tables.len() > MAX_LIST_RESULTS as usize;
        tables.truncate(MAX_LIST_RESULTS as usize);
        Ok(CatalogPage {
            items: tables.into_iter().map(TableName).collect(),
            has_more,
        })
    }

    async fn describe_table(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<ColumnDescription>, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        tokio::time::timeout(
            QUERY_TIMEOUT,
            sqlx::query_as::<_, (String, String, String, String)>(
                "SELECT CAST(column_name AS CHAR), CAST(column_type AS CHAR), \
                        CAST(is_nullable AS CHAR), CAST(column_key AS CHAR) \
                 FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY ordinal_position",
            )
            .bind(database)
            .bind(table)
            .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table",
        })?
        .map(column_descriptions)
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "describe table",
        })
    }

    async fn fetch_page(
        &self,
        database: &str,
        table: &str,
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_page_request(request)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(QUERY_TIMEOUT, self.pool.acquire())
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "acquire connection",
            })?
            .map_err(|_| ConnectorError::DatabaseOperation {
                operation: "acquire connection",
            })?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        let metadata_started = Instant::now();
        let columns = tokio::time::timeout(
            QUERY_TIMEOUT,
            sqlx::query_as::<_, (String, String, String, String)>(
                "SELECT CAST(column_name AS CHAR), CAST(column_type AS CHAR), \
                        CAST(is_nullable AS CHAR), CAST(column_key AS CHAR) \
                 FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY ordinal_position",
            )
            .bind(database)
            .bind(table)
            .fetch_all(&mut *connection),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table",
        })?
        .map(column_descriptions)
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "describe table",
        })?;
        let metadata_ms = elapsed_ms(metadata_started);

        validate_visible_columns(&columns)?;
        let projections = preview_projections(&columns);
        let query_plan = build_page_query(database, table, &columns, request, &projections)?;
        let query_started = Instant::now();
        let mut query = sqlx::query(&query_plan.sql);
        for value in &query_plan.filter_values {
            query = query.bind(*value);
        }
        let fetch_limit = request.page_size.saturating_add(1);
        let mut query_rows = tokio::time::timeout(
            QUERY_TIMEOUT,
            query
                .bind(i64::from(fetch_limit))
                .bind(
                    i64::try_from(request.offset)
                        .map_err(|_| ConnectorError::InvalidBrowseRequest)?,
                )
                .fetch_all(&mut *connection),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "fetch table page",
        })?
        .map_err(|_| ConnectorError::DatabaseOperation {
            operation: "fetch table page",
        })?;
        let has_more = query_rows.len() > request.page_size as usize;
        query_rows.truncate(request.page_size as usize);
        let rows = decode_rows(&query_rows, columns.len());
        let query_decode_ms = elapsed_ms(query_started);
        Ok(TablePage {
            columns,
            rows,
            offset: request.offset,
            page_size: request.page_size,
            has_more,
            metrics: TableLoadMetrics {
                connection_acquire_ms,
                metadata_ms,
                query_decode_ms,
                metadata_query_count: 1,
                data_query_count: 1,
            },
            effective_sort: query_plan.effective_sort,
        })
    }
}

fn to_sqlx_tls_mode(mode: TlsMode) -> MySqlSslMode {
    match mode {
        TlsMode::Disabled => MySqlSslMode::Disabled,
        TlsMode::Preferred => MySqlSslMode::Preferred,
        TlsMode::Required => MySqlSslMode::Required,
    }
}

fn validate_bound(kind: &'static str, value: u32, maximum: u32) -> Result<(), ConnectorError> {
    if value == 0 || value > maximum {
        return Err(ConnectorError::BoundExceeded { kind, maximum });
    }
    Ok(())
}

fn validate_page_request(request: &TableBrowseRequest) -> Result<(), ConnectorError> {
    validate_bound("page row limit", request.page_size, MAX_PAGE_ROWS)?;
    if !ALLOWED_PAGE_ROWS.contains(&request.page_size) || request.offset > i64::MAX as u64 {
        return Err(ConnectorError::InvalidBrowseRequest);
    }
    for filter in &request.filters {
        let value_too_long = filter
            .value
            .as_ref()
            .is_some_and(|value| value.chars().count() > MAX_FILTER_CHARACTERS);
        if value_too_long {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        let value_shape_is_valid = match filter.operator {
            FilterOperator::Contains
            | FilterOperator::Equal
            | FilterOperator::NotEqual
            | FilterOperator::GreaterThan
            | FilterOperator::GreaterOrEqual
            | FilterOperator::LessThan
            | FilterOperator::LessOrEqual => filter.value.is_some(),
            FilterOperator::IsNull | FilterOperator::IsNotNull => filter.value.is_none(),
        };
        if !value_shape_is_valid {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
    }
    Ok(())
}

/// Common timestamp-like column-name patterns, normalized to lowercase
/// alphanumerics so `time_created`, `created_at`, and `createdAt` all match
/// the same candidate regardless of underscore or camelCase style. Order sets
/// priority when a table happens to have more than one candidate column.
const HEURISTIC_SORT_CANDIDATES: [&str; 5] =
    ["timecreated", "createdat", "createdtime", "createdon", "ts"];

fn normalize_column_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Picks a reverse-chronological default sort so a table never falls back to
/// the database's arbitrary row order. Only exercised when the caller
/// supplied no explicit sort and no applicable default-sort-rule column.
fn heuristic_default_sort(columns: &[ColumnDescription]) -> Option<TableSort> {
    HEURISTIC_SORT_CANDIDATES.iter().find_map(|candidate| {
        columns
            .iter()
            .find(|column| normalize_column_name(&column.name) == *candidate)
            .map(|column| TableSort {
                column: column.name.clone(),
                direction: SortDirection::Descending,
            })
    })
}

fn resolve_effective_sort(
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
) -> Option<TableSort> {
    if let Some(sort) = &request.sort {
        return Some(sort.clone());
    }
    if let Some(default_sort) = &request.default_sort {
        if columns
            .iter()
            .any(|column| column.name == default_sort.column)
        {
            return Some(default_sort.clone());
        }
    }
    heuristic_default_sort(columns)
}

fn validate_visible_columns(columns: &[ColumnDescription]) -> Result<(), ConnectorError> {
    if columns.is_empty() {
        Err(ConnectorError::TableHasNoColumns)
    } else {
        Ok(())
    }
}

fn column_descriptions(rows: Vec<(String, String, String, String)>) -> Vec<ColumnDescription> {
    rows.into_iter()
        .map(
            |(name, data_type, nullable, column_key)| ColumnDescription {
                name,
                data_type,
                nullable: nullable == "YES",
                column_key,
            },
        )
        .collect()
}

fn preview_projections(columns: &[ColumnDescription]) -> String {
    columns
        .iter()
        .map(|column| {
            format!(
                "LEFT(CAST({} AS CHAR), {}) AS {}",
                quote_identifier(&column.name),
                MAX_PREVIEW_CHARACTERS,
                quote_identifier(&column.name)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug)]
struct PageQueryPlan<'a> {
    sql: String,
    filter_values: Vec<&'a str>,
    effective_sort: Option<TableSort>,
}

fn build_page_query<'a>(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &'a TableBrowseRequest,
    projections: &str,
) -> Result<PageQueryPlan<'a>, ConnectorError> {
    validate_page_request(request)?;
    let mut sql = format!(
        "SELECT {projections} FROM {}.{}",
        quote_identifier(database),
        quote_identifier(table)
    );
    let mut filter_values = Vec::with_capacity(request.filters.len());
    let mut conditions = Vec::with_capacity(request.filters.len());
    for filter in &request.filters {
        let column = validated_column(columns, &filter.column)?;
        let quoted = quote_identifier(&column.name);
        // Ordered comparisons deliberately compare the column natively
        // (never `CAST(col AS CHAR)`) so a numeric/date/time column keeps
        // both its comparison semantics and, when indexed, its index. Only
        // `Contains` casts, since substring search is inherently textual.
        let condition = match filter.operator {
            FilterOperator::Contains => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("LOCATE(?, CAST({quoted} AS CHAR)) > 0")
            }
            FilterOperator::Equal => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} = ?")
            }
            FilterOperator::NotEqual => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} <> ?")
            }
            FilterOperator::GreaterThan => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} > ?")
            }
            FilterOperator::GreaterOrEqual => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} >= ?")
            }
            FilterOperator::LessThan => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} < ?")
            }
            FilterOperator::LessOrEqual => {
                filter_values.push(filter.value.as_deref().unwrap_or_default());
                format!("{quoted} <= ?")
            }
            FilterOperator::IsNull => format!("{quoted} IS NULL"),
            FilterOperator::IsNotNull => format!("{quoted} IS NOT NULL"),
        };
        conditions.push(condition);
    }
    if !conditions.is_empty() {
        write!(&mut sql, " WHERE {}", conditions.join(" AND "))
            .expect("writing to a String cannot fail");
    }

    let effective_sort = resolve_effective_sort(columns, request);
    let mut order_terms = Vec::new();
    if let Some(sort) = &effective_sort {
        let column = validated_column(columns, &sort.column)?;
        let direction = match sort.direction {
            SortDirection::Ascending => "ASC",
            SortDirection::Descending => "DESC",
        };
        order_terms.push(format!("{} {direction}", quote_identifier(&column.name)));
    }

    let primary_key_columns = columns
        .iter()
        .filter(|column| column.column_key == "PRI")
        .collect::<Vec<_>>();
    let deterministic_tie_breakers = if primary_key_columns.is_empty() {
        columns.iter().collect::<Vec<_>>()
    } else {
        primary_key_columns
    };
    for column in deterministic_tie_breakers {
        if effective_sort
            .as_ref()
            .is_some_and(|sort| sort.column == column.name)
        {
            continue;
        }
        order_terms.push(fallback_order_term(column));
    }
    if !order_terms.is_empty() {
        write!(&mut sql, " ORDER BY {}", order_terms.join(", "))
            .expect("writing to a String cannot fail");
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    Ok(PageQueryPlan {
        sql,
        filter_values,
        effective_sort,
    })
}

fn is_safe_fallback_sort_type(data_type: &str) -> bool {
    let normalized = data_type.to_ascii_lowercase();
    let base_type = normalized
        .split(|character: char| character == '(' || character.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    !matches!(
        base_type,
        "tinyblob"
            | "blob"
            | "mediumblob"
            | "longblob"
            | "tinytext"
            | "text"
            | "mediumtext"
            | "longtext"
            | "json"
            | "geometry"
            | "geometrycollection"
            | "point"
            | "multipoint"
            | "linestring"
            | "multilinestring"
            | "polygon"
            | "multipolygon"
    )
}

fn fallback_order_term(column: &ColumnDescription) -> String {
    let quoted = quote_identifier(&column.name);
    if is_safe_fallback_sort_type(&column.data_type) {
        format!("{quoted} ASC")
    } else {
        // HEX accepts strings, binary data, JSON's textual representation and
        // spatial values, giving keyless legacy tables a bounded deterministic
        // fallback without interpolating values or relying on type-specific SQL.
        format!("HEX({quoted}) ASC")
    }
}

fn decode_rows(rows: &[MySqlRow], column_count: usize) -> Vec<Vec<Option<String>>> {
    rows.iter()
        .map(|row| {
            (0..column_count)
                .map(|index| row.try_get::<Option<String>, _>(index).unwrap_or(None))
                .collect()
        })
        .collect()
}

fn validated_column<'a>(
    columns: &'a [ColumnDescription],
    requested: &str,
) -> Result<&'a ColumnDescription, ConnectorError> {
    columns
        .iter()
        .find(|column| column.name == requested)
        .ok_or(ConnectorError::InvalidIdentifier { kind: "column" })
}

fn validate_identifier(value: &str, kind: &'static str) -> Result<(), ConnectorError> {
    if value.is_empty() || value.len() > 64 || value.contains('\0') {
        return Err(ConnectorError::InvalidIdentifier { kind });
    }
    Ok(())
}

fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Returns the component this adapter layer builds upon.
#[must_use]
pub const fn domain_component() -> &'static str {
    my_dbms_domain::COMPONENT_NAME
}

#[cfg(test)]
mod tests {
    use my_dbms_domain::{
        AccessMode, ConnectionConfig, FilterOperator, SortDirection, TableBrowseRequest,
        TableFilter, TableSort, TlsMode,
    };

    use super::{
        build_page_query, quote_identifier, validate_bound, validate_page_request,
        validate_visible_columns, ColumnDescription, ConnectorError, DatabaseExplorer,
        MySqlExplorer, ALLOWED_PAGE_ROWS, MAX_PAGE_ROWS,
    };

    fn columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
            },
            ColumnDescription {
                name: "display`name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: true,
                column_key: String::new(),
            },
        ]
    }

    fn request(page_size: u32) -> TableBrowseRequest {
        TableBrowseRequest {
            offset: 0,
            page_size,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    #[test]
    fn identifiers_are_backtick_escaped() {
        assert_eq!(quote_identifier("orders`archive"), "`orders``archive`");
    }

    #[test]
    fn bounds_are_nonzero_and_capped() {
        assert!(validate_bound("page row limit", 1, MAX_PAGE_ROWS).is_ok());
        assert_eq!(
            validate_bound("page row limit", MAX_PAGE_ROWS + 1, MAX_PAGE_ROWS),
            Err(ConnectorError::BoundExceeded {
                kind: "page row limit",
                maximum: MAX_PAGE_ROWS,
            })
        );
    }

    #[test]
    fn page_sizes_are_limited_to_ui_presets_and_hard_cap() {
        for page_size in ALLOWED_PAGE_ROWS {
            assert!(validate_page_request(&request(page_size)).is_ok());
        }
        for page_size in [0, 1, 24, 26, 500, 501] {
            assert!(validate_page_request(&request(page_size)).is_err());
        }
    }

    #[test]
    fn query_uses_validated_quoted_sort_and_parameter_bound_filter() {
        let request = TableBrowseRequest {
            offset: 50,
            page_size: 25,
            sort: Some(TableSort {
                column: "display`name".to_owned(),
                direction: SortDirection::Descending,
            }),
            filters: vec![TableFilter {
                column: "display`name".to_owned(),
                operator: FilterOperator::Contains,
                value: Some("needle' OR 1=1".to_owned()),
            }],
            default_sort: None,
        };
        let plan = build_page_query("tenant", "people", &columns(), &request, "`id`")
            .expect("known columns should build");

        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` WHERE LOCATE(?, CAST(`display``name` AS CHAR)) > 0 ORDER BY `display``name` DESC, `id` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.filter_values, vec!["needle' OR 1=1"]);
        assert!(!plan.sql.contains("needle"));
    }

    #[test]
    fn multiple_filters_are_combined_with_and_and_each_bound_in_order() {
        let request = TableBrowseRequest {
            offset: 0,
            page_size: 25,
            sort: None,
            filters: vec![
                TableFilter {
                    column: "id".to_owned(),
                    operator: FilterOperator::GreaterThan,
                    value: Some("10".to_owned()),
                },
                TableFilter {
                    column: "display`name".to_owned(),
                    operator: FilterOperator::Contains,
                    value: Some("needle".to_owned()),
                },
            ],
            default_sort: None,
        };
        let plan = build_page_query("tenant", "people", &columns(), &request, "`id`")
            .expect("known columns should build");

        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` WHERE `id` > ? AND LOCATE(?, CAST(`display``name` AS CHAR)) > 0 ORDER BY `id` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.filter_values, vec!["10", "needle"]);
    }

    #[test]
    fn offset_paging_uses_complete_primary_key_as_stable_order() {
        let mut composite = columns();
        composite.push(ColumnDescription {
            name: "tenant_id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
        });
        let default_request = request(25);
        let plan = build_page_query("tenant", "people", &composite, &default_request, "`id`")
            .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `id` ASC, `tenant_id` ASC LIMIT ? OFFSET ?"
        );

        let mut sorted = request(25);
        sorted.sort = Some(TableSort {
            column: "tenant_id".to_owned(),
            direction: SortDirection::Descending,
        });
        let plan = build_page_query("tenant", "people", &composite, &sorted, "`id`")
            .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `tenant_id` DESC, `id` ASC LIMIT ? OFFSET ?"
        );
    }

    #[test]
    fn tables_without_primary_keys_use_all_safe_columns_as_stable_order() {
        let no_primary_key = vec![
            ColumnDescription {
                name: "name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: false,
                column_key: String::new(),
            },
            ColumnDescription {
                name: "created_at".to_owned(),
                data_type: "datetime(6)".to_owned(),
                nullable: false,
                column_key: String::new(),
            },
            ColumnDescription {
                name: "kind".to_owned(),
                data_type: "enum('context','other')".to_owned(),
                nullable: false,
                column_key: String::new(),
            },
        ];
        let default_request = request(25);
        let plan = build_page_query(
            "tenant",
            "events",
            &no_primary_key,
            &default_request,
            "`name`",
        )
        .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `name` FROM `tenant`.`events` ORDER BY `created_at` DESC, `name` ASC, `kind` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(
            plan.effective_sort,
            Some(TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Descending,
            })
        );

        let unsafe_columns = vec![
            ColumnDescription {
                name: "notes".to_owned(),
                data_type: "longtext".to_owned(),
                nullable: true,
                column_key: String::new(),
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "blob".to_owned(),
                nullable: true,
                column_key: String::new(),
            },
            ColumnDescription {
                name: "metadata".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
            },
        ];
        let default_request = request(25);
        let plan = build_page_query(
            "tenant",
            "events",
            &unsafe_columns,
            &default_request,
            "`payload`",
        )
        .expect("keyless legacy columns should receive a universal stable fallback");
        assert_eq!(
            plan.sql,
            "SELECT `payload` FROM `tenant`.`events` ORDER BY HEX(`notes`) ASC, HEX(`payload`) ASC, HEX(`metadata`) ASC LIMIT ? OFFSET ?"
        );
    }

    #[test]
    fn zero_visible_columns_is_a_recoverable_error() {
        assert_eq!(
            validate_visible_columns(&[]),
            Err(ConnectorError::TableHasNoColumns)
        );
    }

    #[test]
    fn all_filter_operators_have_safe_shapes() {
        let cases = [
            (FilterOperator::Equal, Some("42"), "`id` = ?"),
            (FilterOperator::NotEqual, Some("42"), "`id` <> ?"),
            (FilterOperator::GreaterThan, Some("42"), "`id` > ?"),
            (FilterOperator::GreaterOrEqual, Some("42"), "`id` >= ?"),
            (FilterOperator::LessThan, Some("42"), "`id` < ?"),
            (FilterOperator::LessOrEqual, Some("42"), "`id` <= ?"),
            (FilterOperator::IsNull, None, "`id` IS NULL"),
            (FilterOperator::IsNotNull, None, "`id` IS NOT NULL"),
        ];
        for (operator, value, fragment) in cases {
            let request = TableBrowseRequest {
                offset: 0,
                page_size: 50,
                sort: None,
                filters: vec![TableFilter {
                    column: "id".to_owned(),
                    operator,
                    value: value.map(ToOwned::to_owned),
                }],
                default_sort: None,
            };
            let plan = build_page_query("tenant", "people", &columns(), &request, "`id`")
                .expect("valid filter should build");
            assert!(plan.sql.contains(fragment));
            assert_eq!(plan.filter_values, value.into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn unknown_columns_and_invalid_filter_value_shapes_are_rejected() {
        let mut unknown = request(25);
        unknown.sort = Some(TableSort {
            column: "id DESC; DELETE FROM people".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert!(matches!(
            build_page_query("tenant", "people", &columns(), &unknown, "`id`"),
            Err(ConnectorError::InvalidIdentifier { kind: "column" })
        ));

        for (operator, value) in [
            (FilterOperator::Contains, None),
            (FilterOperator::Equal, None),
            (FilterOperator::NotEqual, None),
            (FilterOperator::GreaterThan, None),
            (FilterOperator::GreaterOrEqual, None),
            (FilterOperator::LessThan, None),
            (FilterOperator::LessOrEqual, None),
            (FilterOperator::IsNull, Some("unexpected".to_owned())),
            (FilterOperator::IsNotNull, Some("unexpected".to_owned())),
        ] {
            let mut invalid = request(25);
            invalid.filters = vec![TableFilter {
                column: "id".to_owned(),
                operator,
                value,
            }];
            assert_eq!(
                validate_page_request(&invalid),
                Err(ConnectorError::InvalidBrowseRequest)
            );
        }
    }

    #[test]
    fn heuristic_default_sort_matches_known_timestamp_like_columns() {
        for (column_name, expected_match) in [
            ("time_created", true),
            ("timeCreated", true),
            ("created_at", true),
            ("createdAt", true),
            ("created_time", true),
            ("created_on", true),
            ("ts", true),
            ("Ts", true),
            ("updated_at", false),
            ("name", false),
        ] {
            let candidate = ColumnDescription {
                name: column_name.to_owned(),
                data_type: "datetime".to_owned(),
                nullable: false,
                column_key: String::new(),
            };
            let resolved = super::heuristic_default_sort(std::slice::from_ref(&candidate));
            assert_eq!(
                resolved.is_some(),
                expected_match,
                "column {column_name} expected match={expected_match}"
            );
            if let Some(sort) = resolved {
                assert_eq!(sort.column, column_name);
                assert_eq!(sort.direction, SortDirection::Descending);
            }
        }
    }

    #[test]
    fn effective_sort_priority_prefers_explicit_then_default_then_heuristic() {
        let table_columns = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
            },
            ColumnDescription {
                name: "name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: false,
                column_key: String::new(),
            },
            ColumnDescription {
                name: "created_at".to_owned(),
                data_type: "datetime".to_owned(),
                nullable: false,
                column_key: String::new(),
            },
        ];

        let heuristic_only = request(25);
        assert_eq!(
            super::resolve_effective_sort(&table_columns, &heuristic_only),
            Some(TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Descending,
            })
        );

        let mut with_default = request(25);
        with_default.default_sort = Some(TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert_eq!(
            super::resolve_effective_sort(&table_columns, &with_default),
            Some(TableSort {
                column: "name".to_owned(),
                direction: SortDirection::Ascending,
            })
        );

        let mut default_for_missing_column = request(25);
        default_for_missing_column.default_sort = Some(TableSort {
            column: "does_not_exist".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert_eq!(
            super::resolve_effective_sort(&table_columns, &default_for_missing_column),
            Some(TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Descending,
            })
        );

        let mut with_explicit = request(25);
        with_explicit.sort = Some(TableSort {
            column: "id".to_owned(),
            direction: SortDirection::Ascending,
        });
        with_explicit.default_sort = Some(TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert_eq!(
            super::resolve_effective_sort(&table_columns, &with_explicit),
            Some(TableSort {
                column: "id".to_owned(),
                direction: SortDirection::Ascending,
            })
        );
    }

    #[test]
    fn errors_and_config_debug_redact_passwords() {
        let config = ConnectionConfig {
            host: "db.example.test".into(),
            port: 3306,
            username: "person".into(),
            password: "super-secret".into(),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Required,
        };
        assert!(!format!("{config:?}").contains("super-secret"));
        assert!(!format!(
            "{}",
            ConnectorError::DatabaseOperation {
                operation: "connect"
            }
        )
        .contains("super-secret"));
        assert_eq!(
            ConnectorError::OperationTimedOut {
                operation: "fetch table page"
            }
            .to_string(),
            "database operation timed out: fetch table page"
        );
    }

    #[tokio::test]
    #[ignore = "requires MYSQL_TEST_HOST; optional credentials may be supplied"]
    #[allow(clippy::too_many_lines)]
    async fn integration_connects_with_explicit_configuration() {
        let port = std::env::var("MYSQL_TEST_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3306);
        let config = ConnectionConfig {
            host: std::env::var("MYSQL_TEST_HOST").expect("MYSQL_TEST_HOST must be set"),
            port,
            username: std::env::var("MYSQL_TEST_USERNAME").unwrap_or_default(),
            password: std::env::var("MYSQL_TEST_PASSWORD").unwrap_or_default(),
            access_mode: AccessMode::ReadOnly,
            tls_mode: TlsMode::Disabled,
        };
        let explorer = MySqlExplorer::connect(&config)
            .await
            .expect("test database should connect");
        explorer
            .test_connection()
            .await
            .expect("test database should answer SELECT 1");
        if let Ok(database) = std::env::var("MYSQL_TEST_DATABASE") {
            let databases = explorer
                .list_databases(Some(&database), 10)
                .await
                .expect("database listing should succeed");
            assert!(databases
                .items
                .iter()
                .any(|candidate| candidate.0 == database));
            assert_eq!(
                explorer
                    .resolve_database(&database)
                    .await
                    .expect("exact database lookup should succeed"),
                Some(super::DatabaseName(database.clone()))
            );
            let tables = explorer
                .list_tables(&database)
                .await
                .expect("table listing should succeed");
            let mut selected = None;
            for table in &tables.items {
                let page = explorer
                    .fetch_page(&database, &table.0, &request(25))
                    .await
                    .expect("bounded table page should succeed");
                if !page.rows.is_empty() {
                    selected = Some((table, page));
                    break;
                }
            }
            let (table, page) = selected.expect("database should contain a non-empty table");
            assert!(!page.columns.is_empty());
            assert!(page.rows.len() <= 25);
            assert_eq!(page.metrics.metadata_query_count, 1);
            assert_eq!(page.metrics.data_query_count, 1);
            assert_eq!(page.columns.len(), page.rows[0].len());
            assert_eq!(page.offset, 0);
            assert_eq!(page.page_size, 25);

            let sorted = explorer
                .fetch_page(
                    &database,
                    &table.0,
                    &TableBrowseRequest {
                        offset: 0,
                        page_size: 25,
                        sort: Some(TableSort {
                            column: page.columns[0].name.clone(),
                            direction: SortDirection::Ascending,
                        }),
                        filters: vec![TableFilter {
                            column: page.columns[0].name.clone(),
                            operator: FilterOperator::IsNotNull,
                            value: None,
                        }],
                        default_sort: None,
                    },
                )
                .await
                .expect("validated sort and filter should succeed");
            assert_eq!(sorted.offset, 0);
            if page.has_more {
                let next = explorer
                    .fetch_page(
                        &database,
                        &table.0,
                        &TableBrowseRequest {
                            offset: 25,
                            page_size: 25,
                            sort: Some(TableSort {
                                column: page.columns[0].name.clone(),
                                direction: SortDirection::Ascending,
                            }),
                            filters: Vec::new(),
                            default_sort: None,
                        },
                    )
                    .await
                    .expect("next offset page should succeed");
                assert_eq!(next.offset, 25);
                assert!(next.rows.len() <= 25);
            }
        }
    }
}
