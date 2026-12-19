//! Bounded `MySQL` explorer operations.

use std::{
    fmt::Write as _,
    future::Future,
    io::ErrorKind,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use my_dbms_domain::{
    AccessMode, CellReadRequest, CellUpdateRequest, ConnectionConfig, FilterOperator,
    PrimaryKeyValue, QueryRequest, RowDeleteRequest, SortDirection, TableBrowseRequest,
    TableExportRequest, TableFilter, TableSort, TlsMode,
};
use sqlx::{
    mysql::{
        MySql, MySqlColumn, MySqlConnectOptions, MySqlConnection, MySqlDatabaseError, MySqlPool,
        MySqlPoolOptions, MySqlRow, MySqlSslMode,
    },
    pool::{PoolConnection, PoolConnectionMetadata},
    Column as _, Executor as _, Row, Statement as _, TypeInfo as _,
};
use thiserror::Error;

pub mod completion;
pub mod cross_tenant_compare;
pub mod d1;
pub mod data_quality;
pub mod diagnostics;
pub mod explain_tree;
pub mod object_search;
pub mod query_cancel;
pub mod schema_diagnostics;
pub mod triggers;

pub use query_cancel::{cancel_mysql_query, MysqlCancelOutcome};

use diagnostics::{DiagnosticDetails, DiagnosticOutcome, DiagnosticsRecorder};

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "connectors";

/// The numeric prefix of a `MySQL` `SELECT VERSION()` string. Distribution
/// suffixes such as `-log` or `-MariaDB` are intentionally ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServerVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl ServerVersion {
    /// `EXPLAIN ANALYZE` was introduced in `MySQL` 8.0.18.
    pub const EXPLAIN_ANALYZE_MIN: Self = Self {
        major: 8,
        minor: 0,
        patch: 18,
    };

    /// `EXPLAIN FORMAT=TREE` was introduced in `MySQL` 8.0.16.
    pub const EXPLAIN_TREE_MIN: Self = Self {
        major: 8,
        minor: 0,
        patch: 16,
    };

    #[must_use]
    pub fn supports_explain_analyze(self) -> bool {
        self >= Self::EXPLAIN_ANALYZE_MIN
    }

    #[must_use]
    pub fn supports_explain_tree(self) -> bool {
        self >= Self::EXPLAIN_TREE_MIN
    }
}

fn parse_version_component(raw: Option<&str>) -> Option<u32> {
    let Some(raw) = raw else {
        return Some(0);
    };
    let digits = raw
        .as_bytes()
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    raw[..digits].parse().ok()
}

/// Parses the leading `major.minor.patch` of a server version string. Missing
/// trailing components default to zero; non-numeric text is rejected.
#[must_use]
pub fn parse_mysql_version(text: &str) -> Option<ServerVersion> {
    let mut components = text.trim().split('.');
    Some(ServerVersion {
        major: parse_version_component(components.next())?,
        minor: parse_version_component(components.next())?,
        patch: parse_version_component(components.next())?,
    })
}

/// Catalog results are bounded in memory, while remaining large enough for the
/// multi-tenant clusters this application is designed to inspect.
pub const MAX_LIST_RESULTS: u32 = 5_000;
const MAX_PAGE_ROWS: u32 = 500;
const ALLOWED_PAGE_ROWS: [u32; 4] = [25, 50, 100, 200];
const MAX_PREVIEW_CHARACTERS: u32 = 1_024;
/// Preview bound for cells of `EXPLAIN FORMAT=JSON` result pages. Realistic
/// plan JSON exceeds the ordinary grid cell bound, so the engine uses this
/// wider — but still bounded — limit for EXPLAIN statements. `truncated` is
/// still reported when a plan exceeds it, so callers can reject partial JSON.
pub const MAX_EXPLAIN_PREVIEW_CHARACTERS: u32 = 64 * 1024;
const MAX_FILTER_CHARACTERS: usize = 4_096;
/// Upper bound on how many comma-separated values one `IN` / `NOT IN` filter
/// may carry. Well beyond any hand-typed list, but small enough to keep one
/// statement's parameter count bounded.
const MAX_IN_LIST_ITEMS: usize = 500;
const MAX_CELL_UPDATE_VALUE_BYTES: u32 = 16 * 1024 * 1024;
const MAX_CREATE_TABLE_SQL_BYTES: u32 = 1024 * 1024;
const MAX_PRIMARY_KEY_COLUMNS: usize = 16;

/// Applied once per pooled connection for a read-only profile. `MySQL` reads
/// `transaction_read_only` as the default access mode for every subsequent
/// transaction in that session, so a write that somehow reaches the server
/// fails with a read-only error instead of committing.
const READ_ONLY_SESSION_SETUP: &str = "SET SESSION TRANSACTION READ ONLY";

/// Upper bound on how many rows one delete request may target. Well beyond
/// any single visible page, but small enough to keep one statement's
/// parameter count and blast radius bounded.
const MAX_ROW_DELETE_COUNT: usize = 1000;
/// Ad-hoc query text is bounded well above any hand-written investigation
/// statement while preventing accidental unbounded pastes.
pub const MAX_QUERY_TEXT_CHARACTERS: usize = 32_768;
/// Ad-hoc queries reuse the browse page bound so one result page can never
/// exhaust memory.
pub const MAX_QUERY_ROWS: u32 = MAX_PAGE_ROWS;
/// Hard cap on rows buffered in memory for one ad-hoc query continuation. A
/// continuation decodes this many rows once and serves later pages from that
/// bounded snapshot; it never re-executes or rewrites the user's SQL.
pub const MAX_QUERY_CONTINUATION_ROWS: u32 = 5_000;
/// Default connect timeout, used when a [`ConnectionConfig`] does not carry
/// an explicit override.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u32 = 10;
/// Default page/general query timeout, used when a [`ConnectionConfig`] does
/// not carry an explicit override. Explicit user-requested database sorts use
/// the wider explicit-sort budget instead.
pub const DEFAULT_QUERY_TIMEOUT_SECS: u32 = 15;
/// Floor for an explicit user-requested database sort: unindexed investigation
/// sorts can take far longer than an ordinary bounded page query.
const EXPLICIT_SORT_QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// Substring scans cannot use a normal index, so their page budget is widened.
const CONTAINS_QUERY_TIMEOUT_MULTIPLIER: u32 = 3;
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_POOL_CONNECTIONS: u32 = 4;
/// One repeatable read view for the whole multi-page export. `READ ONLY` is
/// compatible with the session-level read-only default applied at connect.
const EXPORT_SNAPSHOT_START: &str = "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY";
const EXPORT_SNAPSHOT_ROLLBACK: &str = "ROLLBACK";
const EXPORT_SNAPSHOT_WARNINGS: &str = "SELECT @@warning_count";
/// An idle connection older than this is pinged once before it is handed out.
/// Back-to-back queries never pay for a ping; 240s idle reaping stays in place.
const LIVENESS_PING_IDLE_THRESHOLD: Duration = Duration::from_secs(30);
const LIVENESS_PING_TIMEOUT: Duration = Duration::from_secs(2);
// Drops pool connections that sat idle for this long before the MySQL
// server's own `wait_timeout` kills them from underneath us, so acquiring a
// connection never races a server-side close. No ping is added to the hot
// path; this only prunes idle connections between borrows.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(240);
/// Above this optimizer estimate an exact `COUNT(*)` is not attempted: on a
/// large `InnoDB` table the scan cost is measured in seconds, and the browse
/// footer must never make the user wait for a number.
const EXACT_COUNT_ROW_LIMIT: u64 = 1_000_000;
/// A row count is an enrichment, not the page. It degrades to nothing rather
/// than holding a connection for as long as an ordinary query may.
const COUNT_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// Capturing the server connection id of an in-flight ad-hoc query is an
/// enrichment for `KILL QUERY`, never a correctness dependency. A short bound
/// keeps a slow metadata round-trip from adding meaningful latency to every
/// query; on timeout the id is simply left unset.
const CONNECTION_ID_QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const POOL_MAX_LIFETIME: Duration = Duration::from_secs(1_800);
const STATEMENT_CACHE_CAPACITY: usize = 300;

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
    pub is_auto_increment: bool,
}

/// One single-column foreign key from the in-memory schema catalog.
///
/// Composite constraints are deliberately omitted: a related-row jump needs an
/// unambiguous column-to-column mapping, so only keys with exactly one source
/// column and one referencing constraint are retained by extraction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForeignKeyDescription {
    pub column: String,
    pub referenced_table: String,
    pub referenced_column: String,
}

/// A typed, bounded value returned for one visible table cell.
#[derive(Clone, Debug, PartialEq)]
pub enum TableCellValue {
    Null,
    Boolean(bool),
    SignedInteger(i64),
    UnsignedInteger(u64),
    // `FloatingPoint` is retained to match the existing native FFI contract.
    FloatingPoint(f64),
    Decimal(String),
    Text { value: String, truncated: bool },
    Bytes { value: Vec<u8>, truncated: bool },
    Date(String),
    DateTime(String),
    Time(String),
    Json { value: String, truncated: bool },
}

/// Rust-only outcome of one optimistic-concurrency cell write. Deliberately
/// not a `UniFFI` record: only the Rune app calls the guarded entry point, so
/// the Swift ABI is unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuardedCellUpdateOutcome {
    /// The value still matched the loaded snapshot and the `UPDATE` committed.
    Written,
    /// The server value changed since the page was loaded. Nothing was written;
    /// the UI can present the three values and ask for an explicit choice.
    Conflict {
        loaded: Option<String>,
        server: Option<String>,
        mine: Option<String>,
    },
}

/// One complete index definition as reported by `information_schema`.
///
/// `cardinality` repeats per indexed column on the wire; it aggregates to the
/// maximum non-NULL estimate across the index's rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableIndexDescription {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub index_type: String,
    pub cardinality: Option<u64>,
}

/// Table-level values from `information_schema.tables`.
///
/// `table_rows` is an estimate for engines such as `InnoDB`, so the field name
/// deliberately keeps that distinction visible to the UI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableStats {
    pub engine: Option<String>,
    pub collation: Option<String>,
    pub comment: Option<String>,
    pub estimated_rows: Option<u64>,
    pub data_length: Option<u64>,
    pub index_length: Option<u64>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub data_free: Option<u64>,
    pub avg_row_length: Option<u64>,
    pub row_format: Option<String>,
    pub auto_increment_next: Option<u64>,
    pub charset: Option<String>,
}

/// Bounded metadata used by the native table overview screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableOverview {
    pub columns: Vec<ColumnDescription>,
    pub indexes: Vec<TableIndexDescription>,
    pub stats: TableStats,
}

/// A bounded page suitable for the grid preview.
#[derive(Clone, Debug, PartialEq)]
pub struct TablePage {
    pub columns: Vec<ColumnDescription>,
    pub rows: Vec<Vec<TableCellValue>>,
    pub offset: u64,
    pub page_size: u32,
    pub has_more: bool,
    pub metrics: TableLoadMetrics,
    /// The sort actually applied: the caller's explicit sort, the caller's
    /// default-sort-rule fallback, a single auto-increment primary key sorted
    /// descending, a detected heuristic timestamp sort, or `None` when
    /// nothing matched and the page carries no `ORDER BY` at all.
    pub effective_sort: Option<TableSort>,
}

/// One bounded page of complete row values for a complete-table export.
///
/// Unlike [`TablePage`] this carries no `offset` and no bounded previews: the
/// caller advances with `next_primary_key` instead of a row offset, so a table
/// being written to during the export can neither repeat nor skip a row.
#[derive(Clone, Debug, PartialEq)]
pub struct TableExportPage {
    pub columns: Vec<ColumnDescription>,
    pub rows: Vec<Vec<TableCellValue>>,
    pub page_size: u32,
    pub has_more: bool,
    /// The last row's primary key, to start the following page. `None` when the
    /// table has no primary key or a binary key column (the caller then advances
    /// by row count, the only correct option left) and `None` once the table is
    /// exhausted.
    pub next_primary_key: Option<Vec<my_dbms_domain::PrimaryKeyValue>>,
    pub metrics: TableLoadMetrics,
}

/// One bounded grid page that can continue by primary key instead of by row
/// offset. Rust-only: it is deliberately not a `UniFFI` record so the native app
/// contract stays unchanged until a future product decision wires the cursor
/// through the exported browse request and page records.
#[derive(Clone, Debug, PartialEq)]
pub struct KeysetBrowsePage {
    /// The ordinary bounded grid page, identical in shape to an OFFSET page.
    pub page: TablePage,
    /// Exclusive lower bound for the following page. `None` when the table has
    /// no usable key, a custom sort is active, this is an explicit page jump,
    /// or the table is exhausted.
    pub next_primary_key: Option<Vec<PrimaryKeyValue>>,
}

/// How many rows the current browse request matches in total.
///
/// `is_exact` distinguishes a measured `COUNT(*)` from an optimizer estimate
/// so the UI can mark an approximation instead of presenting it as a fact.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TableRowCount {
    pub value: u64,
    pub is_exact: bool,
}

/// A single table cell update is executed only after the target column and
/// ordered primary-key definition have been validated against live metadata.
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
    #[error("database connection failed: {operation}")]
    ConnectionFailed { operation: &'static str },
    #[error("database operation timed out: {operation}")]
    OperationTimedOut { operation: &'static str },
    #[error("table has no visible columns")]
    TableHasNoColumns,
    #[error("connection profile is read-only")]
    ReadOnly,
    #[error("cell update request is invalid")]
    InvalidCellUpdate,
    #[error("row delete request is invalid")]
    InvalidRowDelete,
    #[error("table has no primary key")]
    TableHasNoPrimaryKey,
    #[error("table cell could not be decoded")]
    CellDecode,
    #[error("query statement is not allowed on this connection")]
    InvalidQuery,
    #[error("{operation} is not supported on this connection")]
    UnsupportedOperation { operation: &'static str },
    #[error("write statement affected {actual} rows; expected {expected}")]
    RowCountMismatch { expected: u64, actual: u64 },
}

/// True for `sqlx` failures that mean the pooled connection (or the network
/// path to the server) is broken rather than the statement being rejected: a
/// dead idle connection after sleep or a VPN drop, a refused or unresolvable
/// host, a TLS failure, or a pool that cannot hand out a connection.
/// Server-rejected statements (`Database`), missing rows/columns, and decode
/// problems stay `DatabaseOperation` so callers keep reporting them as
/// query/schema failures instead of connection loss.
fn is_sqlx_connection_error(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::PoolTimedOut
            | sqlx::Error::PoolClosed
            | sqlx::Error::WorkerCrashed
            | sqlx::Error::BeginFailed
    )
}

/// Maps one `sqlx` failure to the stable connector error, preserving the
/// connection-vs-statement distinction so the engine can drop a dead pool
/// and the UI can report connection loss instead of schema staleness.
fn map_sqlx_error(error: &sqlx::Error, operation: &'static str) -> ConnectorError {
    if is_sqlx_connection_error(error) {
        ConnectorError::ConnectionFailed { operation }
    } else {
        ConnectorError::DatabaseOperation { operation }
    }
}

/// Pool counters sampled at the moment an acquire timed out. Kept as a small
/// value type so the saturation rule is unit-testable without a live server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolStateAtFailure {
    pub size: u32,
    pub idle: u32,
}

fn is_pool_saturated(state: PoolStateAtFailure) -> bool {
    state.size >= MAX_POOL_CONNECTIONS && state.idle == 0
}

/// Maps one `sqlx` failure using the owning pool's state at failure time.
///
/// A `PoolTimedOut` with every connection checked out and none idle means the
/// pool is merely saturated: the timeout-class error is returned so callers
/// keep the healthy pool and skip the fresh-state retry. Any other
/// `PoolTimedOut` (the pool is below its cap, so a connect is hanging on a
/// dropped VPN) stays `ConnectionFailed` with today's retry/reconnect path.
/// Callers without pool state keep the historical mapping verbatim.
pub fn map_sqlx_error_with_pool_state(
    error: &sqlx::Error,
    operation: &'static str,
    state: Option<PoolStateAtFailure>,
) -> ConnectorError {
    if matches!(error, sqlx::Error::PoolTimedOut) && state.is_some_and(is_pool_saturated) {
        return ConnectorError::OperationTimedOut { operation };
    }
    map_sqlx_error(error, operation)
}

fn map_acquire_error(
    pool: &MySqlPool,
    error: &sqlx::Error,
    operation: &'static str,
) -> ConnectorError {
    map_sqlx_error_with_pool_state(
        error,
        operation,
        Some(PoolStateAtFailure {
            size: pool.size(),
            idle: u32::try_from(pool.num_idle()).unwrap_or(u32::MAX),
        }),
    )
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
    /// Fetches one bounded, optionally sorted and filtered display page using
    /// already-known columns, skipping the `information_schema.columns`
    /// lookup entirely. Callers holding a cached [`ColumnDescription`] list
    /// (for example a persistent schema cache) should prefer this over
    /// [`DatabaseExplorer::fetch_page`] to avoid a redundant metadata query.
    async fn fetch_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError>;
    /// Rust-only multi-key variant of [`DatabaseExplorer::fetch_page_with_columns`].
    /// `extra_sorts` are validated secondary keys appended after the request's
    /// primary sort, in descending priority. The default ignores them so every
    /// existing connector keeps its single-sort behavior unchanged.
    async fn fetch_page_with_columns_and_sorts(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
        extra_sorts: &[TableSort],
    ) -> Result<TablePage, ConnectorError> {
        let _ = extra_sorts;
        self.fetch_page_with_columns(database, table, columns, request)
            .await
    }
    /// Reads one page of complete row values for a complete-table export.
    ///
    /// Deliberately not [`Self::fetch_page_with_columns`]: this projects no
    /// bounded previews and pages forward by primary key, so an export neither
    /// truncates a value nor repeats or skips a row while the table is being
    /// written to. `primary_key_columns` is the ordered primary-key
    /// definition; an empty slice means the table has no primary key and the
    /// page is paged by row offset instead.
    async fn fetch_export_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &TableExportRequest,
    ) -> Result<TableExportPage, ConnectorError>;
    /// Estimates how many rows the browse request's filters match, ignoring
    /// its page size, offset, and sort.
    ///
    /// Runs only the cheap optimizer `EXPLAIN` and never a measured
    /// `COUNT(*)`, so it stays fast on tables where an exact count would
    /// not. The returned value always carries `is_exact = false`.
    async fn estimate_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError>;
    /// Counts the rows the browse request's filters match, ignoring its page
    /// size, offset, and sort.
    ///
    /// This is the on-demand exact path: it reads the optimizer estimate
    /// first and only runs a measured `COUNT(*)` when that estimate is
    /// within [`EXACT_COUNT_ROW_LIMIT`], so a huge table still answers with
    /// an estimate instead of a multi-second scan. Callers that just need a
    /// footer number should prefer [`DatabaseExplorer::estimate_rows`].
    async fn count_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError>;
    /// Updates one cell using an ordered complete primary-key identity.
    async fn update_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError>;
    /// Updates one cell using already-known columns and ordered primary-key
    /// columns, skipping both the `information_schema.columns` lookup and the
    /// primary-key lookup entirely. Callers holding cached metadata must
    /// prefer this over [`DatabaseExplorer::update_cell`].
    async fn update_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError>;
    /// Reads one complete cell value using an ordered primary-key identity.
    /// The result is bounded by the same maximum accepted by cell updates.
    async fn read_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError>;
    /// Reads one complete cell value using already-known columns and ordered
    /// primary-key columns, skipping both the `information_schema.columns`
    /// lookup and the primary-key lookup entirely.
    async fn read_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError>;
    /// Deletes one or more rows using each row's complete ordered
    /// primary-key identity. Returns the number of rows actually deleted.
    async fn delete_rows(
        &self,
        database: &str,
        table: &str,
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError>;
    /// Deletes rows using already-known columns and ordered primary-key
    /// columns, skipping both the `information_schema.columns` lookup and the
    /// primary-key lookup entirely.
    async fn delete_rows_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError>;
    /// Returns the server's exact bounded CREATE TABLE/VIEW definition.
    async fn create_table_sql(&self, database: &str, table: &str)
        -> Result<String, ConnectorError>;
    /// Executes one validated, bounded ad-hoc statement against the given
    /// default database and returns one bounded page of typed cells — a row
    /// page for queries, a single-cell status page for writes and DDL. Which
    /// shapes may run is the connection's access-mode policy.
    async fn execute_query(
        &self,
        database: &str,
        request: &QueryRequest,
    ) -> Result<TablePage, ConnectorError>;
}

/// SQLx-backed `MySQL` 8 explorer. Dropping its futures cancels pending work.
#[derive(Clone)]
pub struct MySqlExplorer {
    pool: MySqlPool,
    access_mode: AccessMode,
    diagnostics: std::sync::Arc<DiagnosticsRecorder>,
    query_timeout: Duration,
    /// Server connection id of the pooled connection most recently used by an
    /// ad-hoc query on this profile. Shared across clones of this explorer and
    /// kept only for the lifetime of the process; never persisted. Captured so
    /// an explicit `KILL QUERY` can target the connection running a query.
    query_connection_id: std::sync::Arc<Mutex<Option<u64>>>,
    /// Process-lifetime memo of `SELECT VERSION()` for this profile. Shared
    /// across clones; never persisted and never prewarmed.
    server_version: std::sync::Arc<OnceLock<ServerVersion>>,
}

impl MySqlExplorer {
    /// Opens a small, timeout-bound pool.
    ///
    /// # Errors
    ///
    /// Returns a stable error when validation, timeout, or connection fails.
    pub async fn connect(config: &ConnectionConfig) -> Result<Self, ConnectorError> {
        Self::connect_with_diagnostics(config, std::sync::Arc::new(DiagnosticsRecorder::new()))
            .await
    }

    /// Number of physical connections the pool currently holds, idle or in use.
    /// Exposed so tests can pin the warm-connection floor that keeps first
    /// paint from paying an extra handshake.
    #[must_use]
    pub fn open_connection_count(&self) -> u32 {
        self.pool.size()
    }

    #[cfg(test)]
    pub(crate) fn pool_for_test(&self) -> &MySqlPool {
        &self.pool
    }

    /// Opens a pool using a caller-owned diagnostics recorder. The recorder is
    /// off by default; cloning this shared handle occurs only during pool
    /// construction, never per query.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error when validation, timeout, or
    /// connection fails.
    pub async fn connect_with_diagnostics(
        config: &ConnectionConfig,
        diagnostics: std::sync::Arc<DiagnosticsRecorder>,
    ) -> Result<Self, ConnectorError> {
        Self::connect_with_liveness_threshold(config, diagnostics, LIVENESS_PING_IDLE_THRESHOLD)
            .await
    }

    async fn connect_with_liveness_threshold(
        config: &ConnectionConfig,
        diagnostics: std::sync::Arc<DiagnosticsRecorder>,
        idle_threshold: Duration,
    ) -> Result<Self, ConnectorError> {
        let started = Instant::now();
        let tls_mode = match config.tls_mode {
            TlsMode::Disabled => "disabled",
            TlsMode::Preferred => "preferred",
            TlsMode::Required => "required",
        };
        tracing::info!(
            target: "my_dbms_ffi",
            event = "mysql_connect",
            phase = "start",
            tls_mode,
            has_password = !config.password.is_empty()
        );
        if config.host.trim().is_empty() {
            tracing::error!(
                target: "my_dbms_ffi",
                event = "mysql_connect",
                phase = "end",
                outcome = "failure",
                elapsed_ms = elapsed_ms(started),
                failure_kind = "invalid_host"
            );
            return Err(ConnectorError::InvalidIdentifier { kind: "host" });
        }

        let options = mysql_connect_options(config);
        let connect_timeout = Duration::from_secs(u64::from(
            config
                .connect_timeout_secs
                .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS),
        ));
        let query_timeout = Duration::from_secs(u64::from(
            config
                .query_timeout_secs
                .unwrap_or(DEFAULT_QUERY_TIMEOUT_SECS),
        ));
        // `connect_with` opens every `min_connections` connection serially
        // before returning, so each extra warm connection delays the first
        // page by a full handshake. One keeps a connection ready for the page
        // that opens first; the pool grows on demand for concurrent queries.
        let pool_options = MySqlPoolOptions::new()
            .max_connections(MAX_POOL_CONNECTIONS)
            .min_connections(1)
            .acquire_timeout(ACQUIRE_TIMEOUT)
            .test_before_acquire(false)
            .before_acquire(move |connection, metadata| {
                before_acquire_liveness_with_threshold(connection, &metadata, idle_threshold)
            })
            .idle_timeout(Some(POOL_IDLE_TIMEOUT))
            .max_lifetime(Some(POOL_MAX_LIFETIME));
        // Server-side enforcement, not just client policy: every connection a
        // read-only profile opens starts in a read-only transaction scope, so
        // a statement that slips past the query validator still cannot commit
        // a change. Read-write profiles keep the server default.
        let pool_options = match config.access_mode {
            AccessMode::ReadOnly => pool_options
                .after_connect(|connection, _metadata| apply_read_only_session(connection)),
            AccessMode::ReadWrite => pool_options,
        };
        let pool =
            match tokio::time::timeout(connect_timeout, pool_options.connect_with(options)).await {
                Ok(Ok(pool)) => pool,
                Ok(Err(error)) => {
                    tracing::error!(
                        target: "my_dbms_ffi",
                        event = "mysql_connect",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        failure_kind = mysql_connection_failure_kind(&error)
                    );
                    return Err(map_sqlx_error(&error, "connect"));
                }
                Err(_) => {
                    tracing::error!(
                        target: "my_dbms_ffi",
                        event = "mysql_connect",
                        phase = "end",
                        outcome = "timeout",
                        elapsed_ms = elapsed_ms(started),
                        failure_kind = "timeout"
                    );
                    return Err(ConnectorError::OperationTimedOut {
                        operation: "connect",
                    });
                }
            };
        tracing::info!(
            target: "my_dbms_ffi",
            event = "mysql_connect",
            phase = "end",
            outcome = "success",
            elapsed_ms = elapsed_ms(started)
        );
        Ok(Self {
            pool,
            access_mode: config.access_mode,
            diagnostics,
            query_timeout,
            query_connection_id: std::sync::Arc::new(Mutex::new(None)),
            server_version: std::sync::Arc::new(OnceLock::new()),
        })
    }

    /// Builds an explorer around a test-controlled pool.
    #[must_use]
    pub fn from_pool(pool: MySqlPool) -> Self {
        Self {
            pool,
            access_mode: AccessMode::ReadWrite,
            diagnostics: std::sync::Arc::new(DiagnosticsRecorder::new()),
            query_timeout: Duration::from_secs(u64::from(DEFAULT_QUERY_TIMEOUT_SECS)),
            query_connection_id: std::sync::Arc::new(Mutex::new(None)),
            server_version: std::sync::Arc::new(OnceLock::new()),
        }
    }

    /// Builds an explorer around a test-controlled pool and explicit policy.
    #[must_use]
    pub fn from_pool_with_access_mode(pool: MySqlPool, access_mode: AccessMode) -> Self {
        Self {
            pool,
            access_mode,
            diagnostics: std::sync::Arc::new(DiagnosticsRecorder::new()),
            query_timeout: Duration::from_secs(u64::from(DEFAULT_QUERY_TIMEOUT_SECS)),
            query_connection_id: std::sync::Arc::new(Mutex::new(None)),
            server_version: std::sync::Arc::new(OnceLock::new()),
        }
    }

    /// Reads and parses the server version once per profile, memoizing the
    /// result for the lifetime of the process. A failed query is not memoized,
    /// so a transient connection problem can be retried on the next call.
    pub async fn server_version(&self) -> Option<ServerVersion> {
        if let Some(version) = self.server_version.get() {
            return Some(*version);
        }
        let raw: Option<String> = sqlx::query_scalar("SELECT VERSION()")
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()?;
        let version = parse_mysql_version(raw.as_deref()?)?;
        // Two concurrent callers may both fetch; either value is identical and
        // `OnceLock` keeps the first one deterministically.
        let _ = self.server_version.set(version);
        Some(version)
    }

    /// Records the server connection id of the pooled connection that is about
    /// to run an ad-hoc query. Only ids in the non-zero `u32` range accepted by
    /// `KILL QUERY` are stored; a poisoned lock is ignored rather than failing
    /// the query. Shared across clones of this explorer.
    fn remember_query_connection_id(&self, connection_id: u64) {
        if crate::query_cancel::valid_connection_id(connection_id) {
            if let Ok(mut guard) = self.query_connection_id.lock() {
                *guard = Some(connection_id);
            }
        }
    }

    /// Server connection id of the most recent ad-hoc query's connection, or
    /// `None` when no ad-hoc query has run yet (or its id could not be read).
    ///
    /// This is a point-in-time snapshot of the last query's connection, not a
    /// live handle: with concurrent ad-hoc queries on one profile the last
    /// capture wins, and after a query completes the pool may reuse its id for
    /// unrelated work. It is intended for the single in-flight query the UI
    /// lets the user cancel.
    #[must_use]
    pub fn last_query_connection_id(&self) -> Option<u64> {
        self.query_connection_id
            .lock()
            .ok()
            .and_then(|guard| *guard)
    }

    /// Reads the optimizer's estimate for how many rows the count query will
    /// match, without executing it.
    ///
    /// `EXPLAIN` reports the rows the plan expects to examine and the
    /// percentage of them the condition is expected to keep, so their product
    /// is the estimated matching set. An unreadable or absent estimate is
    /// reported as zero, which lets the caller fall through to the exact
    /// count rather than refusing to answer.
    async fn estimated_row_count(
        &self,
        connection: &mut PoolConnection<MySql>,
        database: &str,
        table: &str,
        count_sql: &str,
        filter_values: &[&str],
        count_timeout: CountTimeout,
    ) -> Result<u64, ConnectorError> {
        let sql = format!("EXPLAIN {count_sql}");
        let mut span =
            self.diagnostics
                .begin_statement("estimate rows", Some(database), Some(table), &sql, 1);
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics
                .set_parameters(enabled_span, filter_values.iter().copied());
        }
        let mut query = sqlx::query(&sql);
        for value in filter_values {
            query = query.bind(*value);
        }
        let rows = count_timeout
            .wait("estimate rows", query.fetch_all(&mut **connection))
            .await
            .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "estimate rows")));
        let rows = complete_diagnostic(&self.diagnostics, span, rows, |rows| DiagnosticDetails {
            rows: Some(rows.len() as u64),
            ..DiagnosticDetails::default()
        })?;

        Ok(rows.first().map_or(0, explained_row_estimate))
    }

    /// Acquires one connection for a count enrichment under the count budget
    /// derived from the request filters. Counts degrade to nothing rather
    /// than holding a connection as long as an ordinary query may.
    async fn acquire_count_connection(
        &self,
        count_timeout: CountTimeout,
    ) -> Result<PoolConnection<MySql>, ConnectorError> {
        count_timeout
            .wait("acquire connection", self.pool.acquire())
            .await?
            .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))
    }

    /// Runs the measured `COUNT(*)` for one already-built count query.
    async fn run_exact_count(
        &self,
        connection: &mut PoolConnection<MySql>,
        database: &str,
        table: &str,
        count_sql: &str,
        filter_values: &[&str],
        count_timeout: CountTimeout,
    ) -> Result<TableRowCount, ConnectorError> {
        let mut span = self.diagnostics.begin_statement(
            "count rows",
            Some(database),
            Some(table),
            count_sql,
            1,
        );
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics
                .set_parameters(enabled_span, filter_values.iter().copied());
        }
        let mut query = sqlx::query_scalar::<_, i64>(count_sql);
        for value in filter_values {
            query = query.bind(*value);
        }
        let counted = count_timeout
            .wait("count rows", query.fetch_one(&mut **connection))
            .await
            .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "count rows")));
        let counted =
            complete_diagnostic(&self.diagnostics, span, counted, |_| DiagnosticDetails {
                rows: Some(1),
                columns: Some(1),
                ..DiagnosticDetails::default()
            })?;

        Ok(TableRowCount {
            value: u64::try_from(counted).unwrap_or(0),
            is_exact: true,
        })
    }

    /// Returns the recorder shared by this explorer's pool.
    #[must_use]
    pub fn diagnostics(&self) -> &DiagnosticsRecorder {
        self.diagnostics.as_ref()
    }

    /// Returns the ordered primary-key column names for one table.
    ///
    /// The order comes from `information_schema.statistics.seq_in_index`,
    /// which ordinal column metadata cannot express for composite keys, so
    /// callers must cache this alongside columns rather than re-deriving it.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error when identifiers are invalid, the
    /// primary-key query times out, or the table has no primary key.
    pub async fn describe_primary_key(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<String>, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        fetch_primary_key_columns(
            &self.pool,
            database,
            table,
            &self.diagnostics,
            self.query_timeout,
        )
        .await
    }

    /// Fetches the table's unambiguous single-column foreign keys.
    ///
    /// The result belongs to the in-memory schema tier only: it is never
    /// written to durable state. Composite constraints and columns referenced
    /// by more than one constraint are dropped so a related-row jump can never
    /// guess which target table to open.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid identifier or a failed
    /// or timed-out metadata query.
    pub async fn foreign_keys(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<ForeignKeyDescription>, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        fetch_foreign_keys(
            &self.pool,
            database,
            table,
            &self.diagnostics,
            self.query_timeout,
        )
        .await
    }

    /// Fetches one bounded table metadata snapshot without loading table rows.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error when identifiers are invalid, a
    /// metadata query times out, or `MySQL` rejects an information-schema query.
    pub async fn table_overview(
        &self,
        database: &str,
        table: &str,
    ) -> Result<TableOverview, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;

        let columns = self.describe_table(database, table).await?;
        // CARDINALITY is one of information_schema's signed bigint columns
        // (unlike TABLE_ROWS), so it must decode as i64 before widening,
        // while SEQ_IN_INDEX arrives as INT UNSIGNED.
        let index_sql = "SELECT CAST(index_name AS CHAR), CAST(column_name AS CHAR), non_unique, \
                        CAST(index_type AS CHAR), seq_in_index, cardinality \
                 FROM information_schema.statistics \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY index_name, seq_in_index";
        let mut index_span = self.diagnostics.begin_statement(
            "describe table indexes",
            Some(database),
            Some(table),
            index_sql,
            2,
        );
        if let Some(span) = index_span.as_mut() {
            self.diagnostics.set_parameters(span, [database, table]);
        }
        let index_rows = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_as::<_, (String, String, i64, String, u32, Option<i64>)>(index_sql)
                .bind(database)
                .bind(table)
                .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table indexes",
        })
        .and_then(|rows| rows.map_err(|error| map_sqlx_error(&error, "describe table indexes")));
        let index_rows = complete_diagnostic(&self.diagnostics, index_span, index_rows, |rows| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(6),
                ..DiagnosticDetails::default()
            }
        })?;

        let indexes = group_index_rows(index_rows);

        let stats_sql = "SELECT CAST(t.engine AS CHAR), CAST(t.table_collation AS CHAR), \
                        CAST(t.table_comment AS CHAR), t.table_rows, \
                        t.data_length, t.index_length, t.data_free, t.avg_row_length, \
                        CAST(t.row_format AS CHAR), t.auto_increment, \
                        CAST(t.create_time AS CHAR), CAST(t.update_time AS CHAR), \
                        CAST(c.character_set_name AS CHAR) \
                 FROM information_schema.tables t \
                 LEFT JOIN information_schema.collations c \
                        ON c.collation_name = t.table_collation \
                 WHERE t.table_schema = ? AND t.table_name = ? \
                 LIMIT 1";
        let mut stats_span = self.diagnostics.begin_statement(
            "describe table statistics",
            Some(database),
            Some(table),
            stats_sql,
            2,
        );
        if let Some(span) = stats_span.as_mut() {
            self.diagnostics.set_parameters(span, [database, table]);
        }
        let row = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_as::<_, TableStatsRow>(stats_sql)
                .bind(database)
                .bind(table)
                .fetch_optional(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table statistics",
        })
        .and_then(|row| row.map_err(|error| map_sqlx_error(&error, "describe table statistics")));
        let row = complete_diagnostic(&self.diagnostics, stats_span, row, |row| {
            DiagnosticDetails {
                rows: Some(u64::from(row.is_some())),
                columns: Some(13),
                ..DiagnosticDetails::default()
            }
        })?;

        let stats = table_stats_from_row(row);

        Ok(TableOverview {
            columns,
            indexes,
            stats,
        })
    }

    /// Executes a statement with no prepared result set (a write, DDL, or a
    /// utility with no prepared form) as one raw `COM_QUERY` and reports the
    /// outcome as a single-cell status page (`OK, N rows affected …`). The
    /// grid, export, and inspector treat it like any other page, so no caller
    /// needs a second result shape.
    async fn execute_write_statement(
        &self,
        connection: &mut PoolConnection<MySql>,
        database: &str,
        request: &QueryRequest,
        connection_acquire_ms: u64,
        metadata_ms: u64,
    ) -> Result<TablePage, ConnectorError> {
        let run_started = Instant::now();
        let run_span =
            self.diagnostics
                .begin_statement("run query", Some(database), None, &request.sql, 0);
        let executed = tokio::time::timeout(
            self.query_timeout,
            sqlx::raw_sql(&request.sql).execute(&mut **connection),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "run query",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "run query")));
        let outcome = complete_diagnostic(&self.diagnostics, run_span, executed, |done| {
            DiagnosticDetails {
                rows: Some(done.rows_affected()),
                columns: Some(1),
                ..DiagnosticDetails::default()
            }
        })?;
        Ok(write_status_page(
            outcome.rows_affected(),
            outcome.last_insert_id(),
            elapsed_ms(run_started),
            request.row_limit,
            connection_acquire_ms,
            metadata_ms,
        ))
    }

    /// Executes a read-only plan statement as one raw `COM_QUERY` and returns
    /// its result set as an ordinary bounded page. `COM_STMT_PREPARE` reports
    /// zero columns for `EXPLAIN`/`DESCRIBE`, so the prepared executor cannot
    /// see the plan; the raw stream is the only way to keep it.
    async fn execute_plan_statement(
        &self,
        connection: &mut PoolConnection<MySql>,
        database: &str,
        request: &QueryRequest,
        connection_acquire_ms: u64,
        metadata_ms: u64,
    ) -> Result<TablePage, ConnectorError> {
        let query_started = Instant::now();
        let mut columns: Vec<ColumnDescription> = Vec::new();
        let mut kinds: Vec<ColumnKind> = Vec::new();
        let mut rows: Vec<Vec<TableCellValue>> =
            Vec::with_capacity(usize::try_from(request.row_limit).unwrap_or(usize::MAX));
        let mut has_more = false;
        let fetch_limit = request.row_limit.saturating_add(1);
        let preview_limit = query_result_preview_limit(&request.sql);
        let collect = async {
            let mut stream = sqlx::raw_sql(&request.sql).fetch(&mut **connection);
            while let Some(row) = stream.next().await {
                let row = row.map_err(|error| map_sqlx_error(&error, "run query"))?;
                if columns.is_empty() {
                    columns = row
                        .columns()
                        .iter()
                        .map(result_column_description)
                        .collect();
                    validate_visible_columns(&columns)?;
                    kinds = column_kinds(&columns);
                }
                rows.push(decode_query_row_with_limit(&row, &kinds, preview_limit)?);
                if rows.len() >= fetch_limit as usize {
                    has_more = true;
                    break;
                }
            }
            Ok::<(), ConnectorError>(())
        };
        let run_span =
            self.diagnostics
                .begin_statement("run query", Some(database), None, &request.sql, 0);
        let run_result = tokio::time::timeout(self.query_timeout, collect)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "run query",
            })
            .and_then(|result| result);
        complete_diagnostic(&self.diagnostics, run_span, run_result, |()| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(columns.len() as u64),
                ..DiagnosticDetails::default()
            }
        })?;
        rows.truncate(request.row_limit as usize);
        let query_decode_ms = elapsed_ms(query_started);
        Ok(TablePage {
            columns,
            rows,
            offset: 0,
            page_size: request.row_limit,
            has_more,
            metrics: TableLoadMetrics {
                connection_acquire_ms,
                metadata_ms,
                query_decode_ms,
                metadata_query_count: 0,
                data_query_count: 1,
            },
            effective_sort: None,
        })
    }
}

/// Streaming helpers for `MySQL` query execution. `execute_query_buffered`
/// shares the exact validation path with the trait's `execute_query`.
impl MySqlExplorer {
    /// Decode up to `row_cap` rows in one statement execution. The caller's
    /// display `row_limit` is still validated through [`validate_query_request`],
    /// so the access-mode policy and single-statement gate are identical to
    /// [`Self::execute_query`]; only the number of buffered rows changes.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid database or request, a
    /// statement rejected by the access-mode policy, a connection or query
    /// failure, or a timeout.
    pub async fn execute_query_buffered(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
    ) -> Result<TablePage, ConnectorError> {
        self.execute_query_inner(
            database,
            request,
            row_cap.min(MAX_QUERY_CONTINUATION_ROWS),
            None,
        )
        .await
    }

    /// Runs one ad-hoc query, writing the captured connection id into `capture_slot`
    /// at the moment the pooled connection is acquired — before the statement
    /// executes — so a caller monitoring that slot can target a live query.
    ///
    /// The slot is private to this one call: concurrent queries have separate
    /// slots, so one cannot overwrite another. This is Rust-only; no exported
    /// type changes.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid database or request, a
    /// statement rejected by the access-mode policy, a connection or query
    /// failure, or a timeout.
    pub async fn execute_query_with_connection_id(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
        capture_slot: Option<&std::sync::Arc<std::sync::Mutex<Option<u64>>>>,
    ) -> Result<TablePage, ConnectorError> {
        self.execute_query_inner(database, request, row_cap, capture_slot)
            .await
    }

    /// Reads the server connection id from the connection this ad-hoc query
    /// already checked out of the pool. No extra pool checkout or connection is
    /// created, so this cannot leak or grow the pool. It is best-effort: any
    /// failure leaves the id unset and never fails the caller's query.
    async fn capture_query_connection_id(
        &self,
        connection: &mut PoolConnection<MySql>,
    ) -> Option<u64> {
        let id = tokio::time::timeout(
            CONNECTION_ID_QUERY_TIMEOUT,
            sqlx::query_scalar::<_, u64>("SELECT CONNECTION_ID()").fetch_one(&mut **connection),
        )
        .await;
        match id {
            Ok(Ok(id)) if crate::query_cancel::valid_connection_id(id) => {
                // Keep the legacy last-id slot for existing callers.
                self.remember_query_connection_id(id);
                Some(id)
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn execute_query_inner(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
        capture_slot: Option<&std::sync::Arc<std::sync::Mutex<Option<u64>>>>,
    ) -> Result<TablePage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_query_request(request, self.access_mode)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(self.query_timeout, self.pool.acquire())
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "acquire connection",
            })?
            .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        // Capture the exact connection that will run this statement so the
        // caller can cancel a long-running query with KILL QUERY. This runs on
        // the already-acquired connection and is best-effort. The caller's
        // private slot (when present) receives the id now, before the statement
        // executes, so a Stop click during the query can resolve it.
        let captured_id = self.capture_query_connection_id(&mut connection).await;
        if let (Some(id), Some(slot)) = (captured_id, capture_slot) {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(id);
            }
        }

        let metadata_started = Instant::now();
        let use_database = format!("USE {}", quote_identifier(database));
        // `USE` is rejected by the prepared-statement protocol (MySQL error
        // 1295), so it must go out as an unprepared COM_QUERY statement.
        let use_span = self.diagnostics.begin_statement(
            "select database",
            Some(database),
            None,
            &use_database,
            0,
        );
        let use_result = tokio::time::timeout(
            self.query_timeout,
            sqlx::raw_sql(&use_database).execute(&mut *connection),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "select database",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "select database")));
        complete_diagnostic(&self.diagnostics, use_span, use_result, |_| {
            DiagnosticDetails::default()
        })?;

        // Plan statements cannot be described through the prepared protocol,
        // so route them past the prepare/write-status split entirely.
        if query_is_plan_statement(&request.sql) {
            return self
                .execute_plan_statement(
                    &mut connection,
                    database,
                    request,
                    connection_acquire_ms,
                    elapsed_ms(metadata_started),
                )
                .await;
        }

        // One cached prepare supplies result columns even when the statement
        // matches zero rows. Going through `prepare` (not `describe`) keeps
        // the statement in the connection's statement cache, so the execution
        // below reuses it instead of preparing the same SQL a second time.
        // Statements with no prepared form (some utilities) or no result set
        // (writes, DDL) fall through to the raw-execute status path instead;
        // validation has already enforced the access-mode policy above.
        let prepare_span = self.diagnostics.begin_statement(
            "prepare query",
            Some(database),
            None,
            &request.sql,
            0,
        );
        let statement_result =
            tokio::time::timeout(self.query_timeout, (&mut *connection).prepare(&request.sql))
                .await
                .map_err(|_| ConnectorError::OperationTimedOut {
                    operation: "prepare query",
                })
                .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "prepare query")));
        let prepared = complete_diagnostic(
            &self.diagnostics,
            prepare_span,
            statement_result,
            |statement| DiagnosticDetails {
                columns: Some(statement.columns().len() as u64),
                ..DiagnosticDetails::default()
            },
        );
        let metadata_ms = elapsed_ms(metadata_started);
        let statement = match prepared {
            Ok(statement) => statement,
            Err(_) if self.access_mode == AccessMode::ReadWrite => {
                return self
                    .execute_write_statement(
                        &mut connection,
                        database,
                        request,
                        connection_acquire_ms,
                        metadata_ms,
                    )
                    .await;
            }
            Err(error) => return Err(error),
        };
        let columns: Vec<ColumnDescription> = statement
            .columns()
            .iter()
            .map(result_column_description)
            .collect();
        if columns.is_empty() {
            // No result set: an OK-packet statement (a write or DDL). Reads
            // always describe at least one column, so this branch only serves
            // what validation admitted for the profile's access mode.
            return self
                .execute_write_statement(
                    &mut connection,
                    database,
                    request,
                    connection_acquire_ms,
                    metadata_ms,
                )
                .await;
        }
        validate_visible_columns(&columns)?;

        let query_started = Instant::now();
        // The row cap is enforced by the stream itself, independent of any
        // LIMIT the statement carries: at most `row_limit + 1` rows are ever
        // decoded, and each raw row is converted to bounded cell values before
        // the next one is pulled, so oversized TEXT/BLOB payloads can never
        // accumulate across the page.
        let fetch_limit = row_cap.saturating_add(1);
        let mut rows: Vec<Vec<TableCellValue>> =
            Vec::with_capacity(usize::try_from(row_cap).unwrap_or(usize::MAX));
        let kinds = column_kinds(&columns);
        let preview_limit = query_result_preview_limit(&request.sql);
        let mut has_more = false;
        let collect = async {
            let mut stream = sqlx_core::query::query_statement(&statement).fetch(&mut *connection);
            while let Some(row) = stream.next().await {
                let row = row.map_err(|error| map_sqlx_error(&error, "run query"))?;
                rows.push(decode_query_row_with_limit(&row, &kinds, preview_limit)?);
                if rows.len() >= fetch_limit as usize {
                    has_more = true;
                    break;
                }
            }
            Ok::<(usize, bool), ConnectorError>((rows.len(), has_more))
        };
        let run_span =
            self.diagnostics
                .begin_statement("run query", Some(database), None, &request.sql, 0);
        let run_result = tokio::time::timeout(self.query_timeout, collect)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "run query",
            })
            .and_then(|result| result);
        let _ = complete_diagnostic(&self.diagnostics, run_span, run_result, |(row_count, _)| {
            DiagnosticDetails {
                rows: Some(*row_count as u64),
                columns: Some(columns.len() as u64),
                ..DiagnosticDetails::default()
            }
        })?;
        drop(connection);
        rows.truncate(row_cap as usize);
        let query_decode_ms = elapsed_ms(query_started);
        Ok(TablePage {
            columns,
            rows,
            offset: 0,
            page_size: row_cap,
            has_more,
            metrics: TableLoadMetrics {
                connection_acquire_ms,
                metadata_ms,
                query_decode_ms,
                metadata_query_count: 0,
                data_query_count: 1,
            },
            effective_sort: None,
        })
    }

    /// Fetches one bounded grid page that can continue by primary key instead
    /// of by row offset. Rust-only: the exported browse surface is unchanged.
    ///
    /// Keyset paging is used only for a default key ordering (a sole primary
    /// key or a non-null unique column) with no explicit custom sort. Every
    /// other case — custom sorts, key-less tables, non-comparable keys, and
    /// explicit page jumps — falls back byte-for-byte to the ordinary OFFSET
    /// path and reports no continuation cursor.
    ///
    /// # Errors
    ///
    /// Returns the connector error for an invalid identifier or request, a
    /// malformed cursor, a failed/cancelled query, or a timeout.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_keyset_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
        cursor: Option<&[PrimaryKeyValue]>,
    ) -> Result<KeysetBrowsePage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_page_request(request)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(
            effective_query_timeout(&request.filters, self.query_timeout),
            self.pool.acquire(),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "acquire connection",
        })?
        .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        fetch_keyset_page_rows(
            &mut connection,
            database,
            table,
            columns,
            request,
            cursor,
            FetchedMetadataTiming {
                connection_acquire_ms,
                metadata_ms: 0,
                metadata_query_count: 0,
            },
            &self.diagnostics,
            self.query_timeout,
        )
        .await
    }
}

impl DatabaseExplorer for MySqlExplorer {
    async fn test_connection(&self) -> Result<(), ConnectorError> {
        let sql = "SELECT 1";
        let span = self
            .diagnostics
            .begin_statement("test connection", None, None, sql, 0);
        let result = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_scalar::<_, i32>(sql).fetch_one(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "test connection",
        })
        .and_then(|value| value.map_err(|error| map_sqlx_error(&error, "test connection")));
        complete_diagnostic(&self.diagnostics, span, result, |_| DiagnosticDetails {
            rows: Some(1),
            columns: Some(1),
            ..DiagnosticDetails::default()
        })
        .map(|_| ())
    }

    async fn create_table_sql(
        &self,
        database: &str,
        table: &str,
    ) -> Result<String, ConnectorError> {
        let query = build_create_table_sql_query(database, table)?;
        let span = self.diagnostics.begin_statement(
            "show create table",
            Some(database),
            Some(table),
            &query,
            0,
        );
        let result = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_as::<_, (String, String)>(&query).fetch_one(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "show create table",
        })
        .and_then(|row| row.map_err(|error| map_sqlx_error(&error, "show create table")));
        let (_, create_sql) =
            complete_diagnostic(&self.diagnostics, span, result, |_| DiagnosticDetails {
                rows: Some(1),
                columns: Some(2),
                ..DiagnosticDetails::default()
            })?;

        if create_sql.len() > MAX_CREATE_TABLE_SQL_BYTES as usize {
            return Err(ConnectorError::BoundExceeded {
                kind: "CREATE TABLE SQL",
                maximum: MAX_CREATE_TABLE_SQL_BYTES,
            });
        }
        Ok(create_sql)
    }

    async fn execute_query(
        &self,
        database: &str,
        request: &QueryRequest,
    ) -> Result<TablePage, ConnectorError> {
        self.execute_query_inner(database, request, request.row_limit, None)
            .await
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
        let sql = if search.is_some_and(|value| !value.is_empty()) {
            "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 WHERE schema_name LIKE CONCAT('%', ?, '%') \
                 ORDER BY schema_name LIMIT ?"
        } else {
            "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 ORDER BY schema_name LIMIT ?"
        };
        let mut span = self.diagnostics.begin_statement(
            "list databases",
            None,
            None,
            sql,
            if search.is_some_and(|value| !value.is_empty()) {
                2
            } else {
                1
            },
        );
        if let Some(enabled_span) = span.as_mut() {
            let mut values = Vec::with_capacity(2);
            if let Some(search) = search.filter(|value| !value.is_empty()) {
                values.push(search.to_owned());
            }
            values.push(fetch_limit.to_string());
            self.diagnostics.set_parameters(enabled_span, values);
        }
        let names = tokio::time::timeout(self.query_timeout, names)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "list databases",
            })
            .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "list databases")));
        let mut names =
            complete_diagnostic(&self.diagnostics, span, names, |names| DiagnosticDetails {
                rows: Some(names.len() as u64),
                columns: Some(1),
                ..DiagnosticDetails::default()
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
        let sql = "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata \
                 WHERE schema_name = ? LIMIT 1";
        let mut span =
            self.diagnostics
                .begin_statement("resolve database", Some(database), None, sql, 1);
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics.set_parameters(enabled_span, [database]);
        }
        let result = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_scalar::<_, String>(sql)
                .bind(database)
                .fetch_optional(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "resolve database",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "resolve database")));
        complete_diagnostic(&self.diagnostics, span, result, |name| DiagnosticDetails {
            rows: Some(u64::from(name.is_some())),
            columns: Some(1),
            ..DiagnosticDetails::default()
        })
        .map(|name| name.map(DatabaseName))
    }

    async fn list_tables(&self, database: &str) -> Result<CatalogPage<TableName>, ConnectorError> {
        validate_identifier(database, "database")?;
        let sql = "SELECT CAST(table_name AS CHAR) FROM information_schema.tables \
                 WHERE table_schema = ? AND table_type = 'BASE TABLE' \
                 ORDER BY table_name LIMIT ?";
        let mut span =
            self.diagnostics
                .begin_statement("list tables", Some(database), None, sql, 2);
        if let Some(enabled_span) = span.as_mut() {
            let limit_value = MAX_LIST_RESULTS.saturating_add(1).to_string();
            self.diagnostics
                .set_parameters(enabled_span, [database, limit_value.as_str()]);
        }
        let tables = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_scalar::<_, String>(sql)
                .bind(database)
                .bind(i64::from(MAX_LIST_RESULTS.saturating_add(1)))
                .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "list tables",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "list tables")));
        let mut tables = complete_diagnostic(&self.diagnostics, span, tables, |tables| {
            DiagnosticDetails {
                rows: Some(tables.len() as u64),
                columns: Some(1),
                ..DiagnosticDetails::default()
            }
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
        let sql = "SELECT CAST(column_name AS CHAR), CAST(column_type AS CHAR), \
                        CAST(is_nullable AS CHAR), CAST(column_key AS CHAR), CAST(extra AS CHAR) \
                 FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY ordinal_position";
        let mut span =
            self.diagnostics
                .begin_statement("describe table", Some(database), Some(table), sql, 2);
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics
                .set_parameters(enabled_span, [database, table]);
        }
        let result = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_as::<_, (String, String, String, String, String)>(sql)
                .bind(database)
                .bind(table)
                .fetch_all(&self.pool),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "describe table")));
        complete_diagnostic(
            &self.diagnostics,
            span,
            result.map(column_descriptions),
            |columns| DiagnosticDetails {
                rows: Some(columns.len() as u64),
                columns: Some(5),
                ..DiagnosticDetails::default()
            },
        )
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
        let mut connection = tokio::time::timeout(
            effective_query_timeout(&request.filters, self.query_timeout),
            self.pool.acquire(),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "acquire connection",
        })?
        .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        let metadata_started = Instant::now();
        let sql = "SELECT CAST(column_name AS CHAR), CAST(column_type AS CHAR), \
                        CAST(is_nullable AS CHAR), CAST(column_key AS CHAR), CAST(extra AS CHAR) \
                 FROM information_schema.columns \
                 WHERE table_schema = ? AND table_name = ? \
                 ORDER BY ordinal_position";
        let mut span =
            self.diagnostics
                .begin_statement("describe table", Some(database), Some(table), sql, 2);
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics
                .set_parameters(enabled_span, [database, table]);
        }
        let columns = tokio::time::timeout(
            self.query_timeout,
            sqlx::query_as::<_, (String, String, String, String, String)>(sql)
                .bind(database)
                .bind(table)
                .fetch_all(&mut *connection),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "describe table",
        })
        .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "describe table")));
        let columns = complete_diagnostic(
            &self.diagnostics,
            span,
            columns.map(column_descriptions),
            |columns| DiagnosticDetails {
                rows: Some(columns.len() as u64),
                columns: Some(5),
                ..DiagnosticDetails::default()
            },
        )?;
        let metadata_ms = elapsed_ms(metadata_started);

        fetch_page_rows(
            &mut connection,
            database,
            table,
            columns,
            request,
            FetchedMetadataTiming {
                connection_acquire_ms,
                metadata_ms,
                metadata_query_count: 1,
            },
            &self.diagnostics,
            self.query_timeout,
            &[],
        )
        .await
    }

    async fn fetch_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_page_request(request)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(
            effective_query_timeout(&request.filters, self.query_timeout),
            self.pool.acquire(),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "acquire connection",
        })?
        .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        fetch_page_rows(
            &mut connection,
            database,
            table,
            columns.to_vec(),
            request,
            FetchedMetadataTiming {
                connection_acquire_ms,
                metadata_ms: 0,
                metadata_query_count: 0,
            },
            &self.diagnostics,
            self.query_timeout,
            &[],
        )
        .await
    }

    async fn fetch_page_with_columns_and_sorts(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
        extra_sorts: &[TableSort],
    ) -> Result<TablePage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_page_request(request)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(
            effective_query_timeout(&request.filters, self.query_timeout),
            self.pool.acquire(),
        )
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "acquire connection",
        })?
        .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        fetch_page_rows(
            &mut connection,
            database,
            table,
            columns.to_vec(),
            request,
            FetchedMetadataTiming {
                connection_acquire_ms,
                metadata_ms: 0,
                metadata_query_count: 0,
            },
            &self.diagnostics,
            self.query_timeout,
            extra_sorts,
        )
        .await
    }

    async fn fetch_export_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &TableExportRequest,
    ) -> Result<TableExportPage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_export_request(request)?;
        let acquire_started = Instant::now();
        let mut connection = tokio::time::timeout(self.query_timeout, self.pool.acquire())
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "acquire connection",
            })?
            .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        let connection_acquire_ms = elapsed_ms(acquire_started);

        fetch_export_page_rows(
            &mut connection,
            database,
            table,
            columns,
            primary_key_columns,
            request,
            FetchedMetadataTiming {
                connection_acquire_ms,
                metadata_ms: 0,
                metadata_query_count: 0,
            },
            &self.diagnostics,
            self.query_timeout,
        )
        .await
    }

    async fn estimate_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        let (count_sql, filter_values) =
            build_count_query(database, table, columns, &request.filters)?;
        let count_timeout = CountTimeout::for_filters(&request.filters);

        let mut connection = self.acquire_count_connection(count_timeout).await?;
        let estimate = self
            .estimated_row_count(
                &mut connection,
                database,
                table,
                &count_sql,
                &filter_values,
                count_timeout,
            )
            .await?;
        Ok(TableRowCount {
            value: estimate,
            is_exact: false,
        })
    }

    async fn count_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        let (count_sql, filter_values) =
            build_count_query(database, table, columns, &request.filters)?;
        let count_timeout = CountTimeout::for_filters(&request.filters);

        let mut connection = self.acquire_count_connection(count_timeout).await?;
        let estimate = self
            .estimated_row_count(
                &mut connection,
                database,
                table,
                &count_sql,
                &filter_values,
                count_timeout,
            )
            .await?;
        if estimate > EXACT_COUNT_ROW_LIMIT {
            return Ok(TableRowCount {
                value: estimate,
                is_exact: false,
            });
        }

        self.run_exact_count(
            &mut connection,
            database,
            table,
            &count_sql,
            &filter_values,
            count_timeout,
        )
        .await
    }

    async fn update_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        guard_cell_update(self.access_mode, database, table, request)?;
        let columns = self.describe_table(database, table).await?;
        let primary_key_columns = self.describe_primary_key(database, table).await?;
        self.update_cell_with_columns(database, table, &columns, &primary_key_columns, request)
            .await
    }

    async fn update_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        guard_cell_update(self.access_mode, database, table, request)?;

        let query_plan =
            build_cell_update_query(database, table, columns, primary_key_columns, request)?;

        let mut query = sqlx::query(&query_plan.sql).bind(request.new_value.as_deref());
        for primary_key in &request.primary_key_values {
            query = query.bind(primary_key.value.as_str());
        }
        let mut span = self.diagnostics.begin_statement(
            "update table cell",
            Some(database),
            Some(table),
            &query_plan.sql,
            primary_key_columns.len().saturating_add(1),
        );
        if let Some(enabled_span) = span.as_mut() {
            let mut values = Vec::with_capacity(request.primary_key_values.len() + 1);
            values.push(request.new_value.as_deref().unwrap_or("NULL").to_owned());
            values.extend(
                request
                    .primary_key_values
                    .iter()
                    .map(|key| key.value.clone()),
            );
            self.diagnostics.set_parameters(enabled_span, values);
        }
        let result = tokio::time::timeout(self.query_timeout, query.execute(&self.pool))
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "update table cell",
            })
            .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "update table cell")));
        complete_diagnostic(&self.diagnostics, span, result, |result| {
            DiagnosticDetails {
                rows: Some(result.rows_affected()),
                ..DiagnosticDetails::default()
            }
        })?;
        Ok(())
    }

    async fn read_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        guard_cell_read(database, table, request)?;
        let columns = self.describe_table(database, table).await?;
        let primary_key_columns = self.describe_primary_key(database, table).await?;
        self.read_cell_with_columns(database, table, &columns, &primary_key_columns, request)
            .await
    }

    async fn read_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        guard_cell_read(database, table, request)?;

        let query = build_cell_read_query(database, table, columns, primary_key_columns, request)?;
        // OCTET_LENGTH() is reported as a signed BIGINT by MySQL, so it must
        // decode into i64; sqlx rejects u64 without the UNSIGNED column flag.
        let mut statement = sqlx::query_as::<_, (Option<String>, i64)>(&query.sql);
        for primary_key in &request.primary_key_values {
            statement = statement.bind(primary_key.value.as_str());
        }
        let mut span = self.diagnostics.begin_statement(
            "read table cell",
            Some(database),
            Some(table),
            &query.sql,
            primary_key_columns.len(),
        );
        if let Some(enabled_span) = span.as_mut() {
            self.diagnostics.set_parameters(
                enabled_span,
                request
                    .primary_key_values
                    .iter()
                    .map(|key| key.value.as_str()),
            );
        }
        let row = tokio::time::timeout(self.query_timeout, statement.fetch_optional(&self.pool))
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "read table cell",
            })
            .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "read table cell")));
        let row = complete_diagnostic(&self.diagnostics, span, row, |row| DiagnosticDetails {
            rows: Some(u64::from(row.is_some())),
            columns: Some(2),
            ..DiagnosticDetails::default()
        })?;
        let Some((value, value_bytes)) = row else {
            return Ok(None);
        };
        if value_bytes > i64::from(MAX_CELL_UPDATE_VALUE_BYTES) {
            return Err(ConnectorError::BoundExceeded {
                kind: "cell value",
                maximum: MAX_CELL_UPDATE_VALUE_BYTES,
            });
        }
        Ok(value)
    }

    async fn delete_rows(
        &self,
        database: &str,
        table: &str,
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        guard_row_delete(self.access_mode, database, table, request)?;
        let columns = self.describe_table(database, table).await?;
        let primary_key_columns = self.describe_primary_key(database, table).await?;
        self.delete_rows_with_columns(database, table, &columns, &primary_key_columns, request)
            .await
    }

    async fn delete_rows_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        guard_row_delete(self.access_mode, database, table, request)?;

        let plans =
            build_row_delete_statements(database, table, columns, primary_key_columns, request)?;
        let operation = "delete table rows";
        let map_db = |error: sqlx::Error| map_sqlx_error(&error, operation);
        let transaction = async {
            let mut transaction = self.pool.begin().await.map_err(map_db)?;
            for (plan, row) in plans.iter().zip(&request.rows) {
                let mut query = sqlx::query(&plan.sql);
                for primary_key in row {
                    query = query.bind(primary_key.value.as_str());
                }
                let mut span = self.diagnostics.begin_statement(
                    operation,
                    Some(database),
                    Some(table),
                    &plan.sql,
                    row.len(),
                );
                if let Some(enabled_span) = span.as_mut() {
                    self.diagnostics
                        .set_parameters(enabled_span, row.iter().map(|key| key.value.as_str()));
                }
                let result = query.execute(&mut *transaction).await.map_err(map_db);
                let result = complete_diagnostic(&self.diagnostics, span, result, |result| {
                    DiagnosticDetails {
                        rows: Some(result.rows_affected()),
                        ..DiagnosticDetails::default()
                    }
                })?;
                // Dropping the transaction on this early return rolls it back.
                require_single_row_affected(result.rows_affected())?;
            }
            transaction.commit().await.map_err(map_db)?;
            Ok::<u64, ConnectorError>(plans.len() as u64)
        };
        tokio::time::timeout(self.query_timeout, transaction)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut { operation })?
    }
}

impl MySqlExplorer {
    /// Rust-only optimistic-concurrency cell update.
    ///
    /// One transaction acquires the connection, locks and re-reads the target
    /// row with `SELECT ... FOR UPDATE`, compares it to the value the page was
    /// loaded with, and only then runs the `UPDATE` on that same connection.
    /// A changed value returns a typed conflict and the transaction is dropped
    /// without any write. `overwrite` is the explicit user choice to write
    /// anyway. The existing read-only policy is enforced before any database
    /// work, so this entry point cannot bypass it.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an invalid request or identifiers,
    /// a read-only profile, a failed guard read or update, a value conflict
    /// without explicit overwrite, or a timeout.
    // The guard read, conflict decision, and conditional write form one
    // transaction sequence that must stay in this single critical section.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn update_cell_guarded_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellUpdateRequest,
        loaded_value: Option<&str>,
        overwrite: bool,
    ) -> Result<GuardedCellUpdateOutcome, ConnectorError> {
        guard_cell_update(self.access_mode, database, table, request)?;
        let bytes_target =
            mysql_column_kind(&validated_column(columns, &request.target_column)?.data_type)
                == ColumnKind::Bytes;

        let read_plan = build_cell_read_for_update_query(
            database,
            table,
            columns,
            primary_key_columns,
            &CellReadRequest {
                target_column: request.target_column.clone(),
                primary_key_values: request.primary_key_values.clone(),
            },
        )?;
        let update_plan =
            build_cell_update_query(database, table, columns, primary_key_columns, request)?;

        let operation = "guarded update table cell";
        let map_db = |error: sqlx::Error| map_sqlx_error(&error, operation);
        let read_sql = read_plan.sql;
        let update_sql = update_plan.sql;
        let key_values: Vec<String> = request
            .primary_key_values
            .iter()
            .map(|key| key.value.clone())
            .collect();
        let loaded = loaded_value.map(str::to_owned);
        let mine = request.new_value.clone();
        let primary_key_count = primary_key_columns.len();
        let diagnostics = &self.diagnostics;
        let request = request.clone();

        tokio::time::timeout(self.query_timeout, async {
            let mut transaction = self.pool.begin().await.map_err(map_db)?;

            let mut read_query = sqlx::query_as::<_, (Option<String>, i64)>(&read_sql);
            for value in &key_values {
                read_query = read_query.bind(value.as_str());
            }
            let read_span = diagnostics.begin_statement(
                "guard read table cell",
                Some(database),
                Some(table),
                &read_sql,
                key_values.len(),
            );
            let read_result = read_query
                .fetch_optional(&mut *transaction)
                .await
                .map_err(map_db);
            let read_result = complete_diagnostic(diagnostics, read_span, read_result, |row| {
                DiagnosticDetails {
                    rows: Some(u64::from(row.is_some())),
                    columns: Some(2),
                    ..DiagnosticDetails::default()
                }
            })?;
            let Some((server, server_bytes)) = read_result else {
                return Err(ConnectorError::RowCountMismatch {
                    expected: 1,
                    actual: 0,
                });
            };
            if server_bytes > i64::from(MAX_CELL_UPDATE_VALUE_BYTES) {
                return Err(ConnectorError::BoundExceeded {
                    kind: "cell value",
                    maximum: MAX_CELL_UPDATE_VALUE_BYTES,
                });
            }
            if !overwrite && !guarded_value_unchanged(bytes_target, server.as_deref(), loaded_value)
            {
                // Dropping the transaction rolls back the row lock. No UPDATE
                // statement is ever built or executed on this path.
                return Ok(GuardedCellUpdateOutcome::Conflict {
                    loaded,
                    server: guarded_conflict_server(bytes_target, server.as_deref()),
                    mine,
                });
            }

            let mut update_query = sqlx::query(&update_sql).bind(request.new_value.as_deref());
            for value in &key_values {
                update_query = update_query.bind(value.as_str());
            }
            let update_span = diagnostics.begin_statement(
                operation,
                Some(database),
                Some(table),
                &update_sql,
                primary_key_count.saturating_add(1),
            );
            let update_result = update_query
                .execute(&mut *transaction)
                .await
                .map_err(map_db);
            let update_result =
                complete_diagnostic(diagnostics, update_span, update_result, |done| {
                    DiagnosticDetails {
                        rows: Some(done.rows_affected()),
                        ..DiagnosticDetails::default()
                    }
                })?;
            require_single_row_affected(update_result.rows_affected())?;
            transaction.commit().await.map_err(map_db)?;
            Ok(GuardedCellUpdateOutcome::Written)
        })
        .await
        .map_err(|_| ConnectorError::OperationTimedOut { operation })?
    }
}

async fn fetch_primary_key_columns(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    diagnostics: &DiagnosticsRecorder,
    query_timeout: Duration,
) -> Result<Vec<String>, ConnectorError> {
    let sql = "SELECT CAST(column_name AS CHAR) \
             FROM information_schema.statistics \
             WHERE table_schema = ? AND table_name = ? AND index_name = 'PRIMARY' \
             ORDER BY seq_in_index";
    let mut span =
        diagnostics.begin_statement("describe primary key", Some(database), Some(table), sql, 2);
    if let Some(enabled_span) = span.as_mut() {
        diagnostics.set_parameters(enabled_span, [database, table]);
    }
    let columns = tokio::time::timeout(
        query_timeout,
        sqlx::query_scalar::<_, String>(sql)
            .bind(database)
            .bind(table)
            .fetch_all(pool),
    )
    .await
    .map_err(|_| ConnectorError::OperationTimedOut {
        operation: "describe primary key",
    })
    .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "describe primary key")));
    let columns = complete_diagnostic(diagnostics, span, columns, |columns| DiagnosticDetails {
        rows: Some(columns.len() as u64),
        columns: Some(1),
        ..DiagnosticDetails::default()
    })?;
    if columns.is_empty() {
        return Err(ConnectorError::TableHasNoPrimaryKey);
    }
    if columns.len() > MAX_PRIMARY_KEY_COLUMNS {
        return Err(ConnectorError::InvalidCellUpdate);
    }
    Ok(columns)
}

/// Extracts only single-column, unambiguous foreign keys from one table's
/// `key_column_usage` rows. Each row is `(constraint, column, referenced table,
/// referenced column)`. Constraints spanning several columns and columns that
/// participate in more than one single-column constraint are skipped rather
/// than guessed at.
fn single_column_foreign_keys(
    rows: Vec<(String, String, String, String)>,
) -> Vec<ForeignKeyDescription> {
    let mut by_constraint: std::collections::HashMap<String, Vec<(String, String, String)>> =
        std::collections::HashMap::new();
    for (constraint, column, referenced_table, referenced_column) in rows {
        by_constraint.entry(constraint).or_default().push((
            column,
            referenced_table,
            referenced_column,
        ));
    }
    let mut by_column: std::collections::HashMap<String, ForeignKeyDescription> =
        std::collections::HashMap::new();
    let mut ambiguous = std::collections::HashSet::new();
    for columns in by_constraint.into_values() {
        let [(column, referenced_table, referenced_column)] = columns.as_slice() else {
            continue;
        };
        let key = ForeignKeyDescription {
            column: column.clone(),
            referenced_table: referenced_table.clone(),
            referenced_column: referenced_column.clone(),
        };
        if by_column.insert(column.clone(), key).is_some() {
            ambiguous.insert(column.clone());
        }
    }
    let mut keys: Vec<ForeignKeyDescription> = by_column
        .into_iter()
        .filter(|(column, _)| !ambiguous.contains(column))
        .map(|(_, key)| key)
        .collect();
    keys.sort_by(|left, right| left.column.cmp(&right.column));
    keys
}

/// Returns the jump target for `column` only when the catalog has exactly one
/// unambiguous foreign key for it.
#[must_use]
pub fn foreign_key_target<'a>(
    keys: &'a [ForeignKeyDescription],
    column: &str,
) -> Option<&'a ForeignKeyDescription> {
    let mut matches = keys.iter().filter(|key| key.column == column);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// Foreign keys are only usable for a one-hop jump when the referenced table
/// lives in the browse database: the caller has no schema context for a
/// cross-schema target. Filtering here keeps `ForeignKeyDescription` unchanged
/// and prevents an accidental jump into the wrong tenant schema.
const FOREIGN_KEY_SQL: &str = "SELECT CAST(constraint_name AS CHAR), CAST(column_name AS CHAR), \
       CAST(referenced_table_name AS CHAR), CAST(referenced_column_name AS CHAR) \
       FROM information_schema.key_column_usage \
       WHERE table_schema = ? AND table_name = ? AND referenced_table_schema = ? \
       AND referenced_table_name IS NOT NULL AND referenced_column_name IS NOT NULL \
       ORDER BY constraint_name, ordinal_position";

async fn fetch_foreign_keys(
    pool: &MySqlPool,
    database: &str,
    table: &str,
    diagnostics: &DiagnosticsRecorder,
    query_timeout: Duration,
) -> Result<Vec<ForeignKeyDescription>, ConnectorError> {
    let sql = FOREIGN_KEY_SQL;
    let mut span =
        diagnostics.begin_statement("describe foreign keys", Some(database), Some(table), sql, 2);
    if let Some(enabled_span) = span.as_mut() {
        diagnostics.set_parameters(enabled_span, [database, table]);
    }
    let rows = tokio::time::timeout(
        query_timeout,
        sqlx::query_as::<_, (String, String, String, String)>(sql)
            .bind(database)
            .bind(table)
            .bind(database)
            .fetch_all(pool),
    )
    .await
    .map_err(|_| ConnectorError::OperationTimedOut {
        operation: "describe foreign keys",
    })
    .and_then(|result| result.map_err(|error| map_sqlx_error(&error, "describe foreign keys")));
    let rows = complete_diagnostic(diagnostics, span, rows, |rows| DiagnosticDetails {
        rows: Some(rows.len() as u64),
        columns: Some(4),
        ..DiagnosticDetails::default()
    })?;
    Ok(single_column_foreign_keys(rows))
}

/// Timing and contract counters for however `columns` was obtained, shared
/// between a fresh `information_schema.columns` lookup and a cache hit.
struct FetchedMetadataTiming {
    connection_acquire_ms: u64,
    metadata_ms: u64,
    metadata_query_count: u8,
}

/// Runs the row query and decode step shared by [`MySqlExplorer::fetch_page`]
/// and [`MySqlExplorer::fetch_page_with_columns`]; the two differ only in how
/// `columns` and `timing` were obtained.
#[allow(clippy::too_many_arguments)]
async fn fetch_page_rows(
    connection: &mut PoolConnection<MySql>,
    database: &str,
    table: &str,
    columns: Vec<ColumnDescription>,
    request: &TableBrowseRequest,
    timing: FetchedMetadataTiming,
    diagnostics: &DiagnosticsRecorder,
    query_timeout: Duration,
    extra_sorts: &[TableSort],
) -> Result<TablePage, ConnectorError> {
    validate_visible_columns(&columns)?;
    let projections = preview_projections(&columns);
    let query_plan = build_page_query_with_sorts(
        database,
        table,
        &columns,
        request,
        &projections,
        extra_sorts,
    )?;
    let query_started = Instant::now();
    let mut query = sqlx::query(&query_plan.sql);
    for value in &query_plan.filter_values {
        query = query.bind(*value);
    }
    let fetch_limit = request.page_size.saturating_add(1);
    let mut statement = diagnostics.begin_statement(
        "fetch table page",
        Some(database),
        Some(table),
        &query_plan.sql,
        query_plan.filter_values.len().saturating_add(2),
    );
    if let Some(enabled_span) = statement.as_mut() {
        let mut values: Vec<String> = query_plan
            .filter_values
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        values.push(fetch_limit.to_string());
        values.push(request.offset.to_string());
        diagnostics.set_parameters(enabled_span, values);
    }
    // Rows stream straight into bounded cell values: at most
    // `page_size + 1` rows are ever decoded, and each raw row is converted
    // before the next one is pulled, so neither raw rows nor oversized
    // TEXT/BLOB payloads accumulate across the page.
    let kinds = column_kinds(&columns);
    let row_capacity = usize::try_from(request.page_size).unwrap_or(usize::MAX);
    let collect = async {
        let mut stream = query
            .bind(i64::from(fetch_limit))
            .bind(i64::try_from(request.offset).map_err(|_| ConnectorError::InvalidBrowseRequest)?)
            .fetch(&mut **connection);
        let mut rows: Vec<Vec<TableCellValue>> = Vec::with_capacity(row_capacity);
        let mut has_more = false;
        while let Some(row) = stream.next().await {
            let row = row.map_err(|error| map_sqlx_error(&error, "fetch table page"))?;
            rows.push(decode_row(&row, &kinds)?);
            if rows.len() >= fetch_limit as usize {
                has_more = true;
                break;
            }
        }
        Ok::<(Vec<Vec<TableCellValue>>, bool), ConnectorError>((rows, has_more))
    };
    let query_result =
        tokio::time::timeout(table_page_query_timeout(request, query_timeout), collect)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "fetch table page",
            })
            .and_then(|result| result);
    let (mut rows, has_more) =
        complete_diagnostic(diagnostics, statement, query_result, |(rows, _)| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(columns.len() as u64),
                ..DiagnosticDetails::default()
            }
        })?;
    rows.truncate(request.page_size as usize);
    let query_decode_ms = elapsed_ms(query_started);
    Ok(TablePage {
        columns,
        rows,
        offset: request.offset,
        page_size: request.page_size,
        has_more,
        metrics: TableLoadMetrics {
            connection_acquire_ms: timing.connection_acquire_ms,
            metadata_ms: timing.metadata_ms,
            query_decode_ms,
            metadata_query_count: timing.metadata_query_count,
            data_query_count: 1,
        },
        effective_sort: query_plan.effective_sort,
    })
}

/// Runs the keyset browse query and decode step. Ineligible requests delegate
/// to [`fetch_page_rows`] so OFFSET remains the single source of truth for the
/// fallback cases (custom sorts, key-less or non-comparable keys, page jumps).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn fetch_keyset_page_rows(
    connection: &mut PoolConnection<MySql>,
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
    cursor: Option<&[PrimaryKeyValue]>,
    timing: FetchedMetadataTiming,
    diagnostics: &DiagnosticsRecorder,
    query_timeout: Duration,
) -> Result<KeysetBrowsePage, ConnectorError> {
    validate_visible_columns(columns)?;
    let projections = preview_projections(columns);
    let Some(plan) =
        build_keyset_page_query(database, table, columns, request, &projections, cursor)?
    else {
        return fetch_page_rows(
            connection,
            database,
            table,
            columns.to_vec(),
            request,
            timing,
            diagnostics,
            query_timeout,
            &[],
        )
        .await
        .map(|page| KeysetBrowsePage {
            page,
            next_primary_key: None,
        });
    };

    let query_started = Instant::now();
    let mut query = sqlx::query(&plan.sql);
    for value in &plan.filter_values {
        query = query.bind(*value);
    }
    for value in &plan.cursor_values {
        query = query.bind(*value);
    }
    let fetch_limit = request.page_size.saturating_add(1);
    let mut statement = diagnostics.begin_statement(
        "fetch table page (keyset)",
        Some(database),
        Some(table),
        &plan.sql,
        plan.filter_values
            .len()
            .saturating_add(plan.cursor_values.len())
            .saturating_add(2),
    );
    if let Some(enabled_span) = statement.as_mut() {
        let mut values: Vec<String> = plan
            .filter_values
            .iter()
            .chain(plan.cursor_values.iter())
            .map(|value| (*value).to_owned())
            .collect();
        values.push(fetch_limit.to_string());
        values.push(request.offset.to_string());
        diagnostics.set_parameters(enabled_span, values);
    }

    let kinds = column_kinds(columns);
    let row_capacity = usize::try_from(request.page_size).unwrap_or(usize::MAX);
    let collect = async {
        let mut stream = query
            .bind(i64::from(fetch_limit))
            .bind(i64::try_from(request.offset).map_err(|_| ConnectorError::InvalidBrowseRequest)?)
            .fetch(&mut **connection);
        let mut rows: Vec<Vec<TableCellValue>> = Vec::with_capacity(row_capacity);
        let mut has_more = false;
        while let Some(row) = stream.next().await {
            let row = row.map_err(|error| map_sqlx_error(&error, "fetch table page"))?;
            rows.push(decode_row(&row, &kinds)?);
            if rows.len() >= fetch_limit as usize {
                has_more = true;
                break;
            }
        }
        Ok::<(Vec<Vec<TableCellValue>>, bool), ConnectorError>((rows, has_more))
    };
    let query_result =
        tokio::time::timeout(table_page_query_timeout(request, query_timeout), collect)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "fetch table page",
            })
            .and_then(|result| result);
    let (mut rows, has_more) =
        complete_diagnostic(diagnostics, statement, query_result, |(rows, _)| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(columns.len() as u64),
                ..DiagnosticDetails::default()
            }
        })?;
    rows.truncate(request.page_size as usize);
    let query_decode_ms = elapsed_ms(query_started);
    let next_primary_key = if has_more {
        let cell = rows
            .last()
            .and_then(|row| row.get(plan.key.projection_index))
            .ok_or(ConnectorError::InvalidBrowseRequest)?;
        Some(vec![PrimaryKeyValue {
            column: plan.key.column_name.clone(),
            value: cell_cursor_text(cell)?,
        }])
    } else {
        None
    };
    Ok(KeysetBrowsePage {
        page: TablePage {
            columns: columns.to_vec(),
            rows,
            offset: request.offset,
            page_size: request.page_size,
            has_more,
            metrics: TableLoadMetrics {
                connection_acquire_ms: timing.connection_acquire_ms,
                metadata_ms: timing.metadata_ms,
                query_decode_ms,
                metadata_query_count: timing.metadata_query_count,
                data_query_count: 1,
            },
            effective_sort: plan.effective_sort,
        },
        next_primary_key,
    })
}

/// Runs the export query and decode step shared by every complete-table export
/// call.
///
/// The `page_size + 1` probe row decides `has_more` without a second query, and
/// the cursor is taken from the last row actually returned so the next page
/// starts exactly where this one ended.
#[allow(clippy::too_many_arguments)]
async fn fetch_export_page_rows(
    connection: &mut PoolConnection<MySql>,
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &TableExportRequest,
    timing: FetchedMetadataTiming,
    diagnostics: &DiagnosticsRecorder,
    query_timeout: Duration,
) -> Result<TableExportPage, ConnectorError> {
    validate_visible_columns(columns)?;
    let plan = build_export_query(database, table, columns, primary_key_columns, request)?;
    let query_started = Instant::now();
    let mut query = sqlx::query(&plan.sql);
    for value in &plan.cursor_values {
        query = query.bind(*value);
    }
    let fetch_limit = request.page_size.saturating_add(1);
    let mut statement = diagnostics.begin_statement(
        "fetch export page",
        Some(database),
        Some(table),
        &plan.sql,
        plan.cursor_values.len().saturating_add(2),
    );
    if let Some(enabled_span) = statement.as_mut() {
        let mut values: Vec<String> = plan
            .cursor_values
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        values.push(fetch_limit.to_string());
        if plan.uses_keyset_paging {
            values.push(format!("offset={}", request.offset));
        } else {
            values.push(request.offset.to_string());
        }
        diagnostics.set_parameters(enabled_span, values);
    }
    let kinds = column_kinds(columns);
    let row_capacity = usize::try_from(request.page_size).unwrap_or(usize::MAX);
    let collect = async {
        let mut stream = query
            .bind(i64::from(fetch_limit))
            .bind(i64::try_from(request.offset).map_err(|_| ConnectorError::InvalidBrowseRequest)?)
            .fetch(&mut **connection);
        let mut rows: Vec<Vec<TableCellValue>> = Vec::with_capacity(row_capacity);
        let mut has_more = false;
        while let Some(row) = stream.next().await {
            let row = row
                .map_err(|error| map_sqlx_error(&error, "fetch export page"))
                .and_then(|row| decode_full_row(&row, &kinds))?;
            rows.push(row);
            if rows.len() >= fetch_limit as usize {
                has_more = true;
                break;
            }
        }
        Ok::<(Vec<Vec<TableCellValue>>, bool), ConnectorError>((rows, has_more))
    };
    let query_result = tokio::time::timeout(export_page_query_timeout(query_timeout), collect)
        .await
        .map_err(|_| ConnectorError::OperationTimedOut {
            operation: "fetch export page",
        })
        .and_then(|result| result);
    let (mut rows, has_more) =
        complete_diagnostic(diagnostics, statement, query_result, |(rows, _)| {
            DiagnosticDetails {
                rows: Some(rows.len() as u64),
                columns: Some(columns.len() as u64),
                ..DiagnosticDetails::default()
            }
        })?;
    rows.truncate(request.page_size as usize);
    let query_decode_ms = elapsed_ms(query_started);
    let next_primary_key = match (has_more, plan.cursor_column_indexes.is_empty()) {
        (true, false) => Some(export_cursor_for_last_row(
            rows.last().ok_or(ConnectorError::InvalidBrowseRequest)?,
            &plan.cursor_column_indexes,
        )?),
        _ => None,
    };
    Ok(TableExportPage {
        columns: columns.to_vec(),
        rows,
        page_size: request.page_size,
        has_more,
        next_primary_key,
        metrics: TableLoadMetrics {
            connection_acquire_ms: timing.connection_acquire_ms,
            metadata_ms: timing.metadata_ms,
            query_decode_ms,
            metadata_query_count: timing.metadata_query_count,
            data_query_count: 1,
        },
    })
}

/// One connection pinned for the duration of a complete-table export.
///
/// The connection is acquired once and held across every page, so
/// `START TRANSACTION WITH CONSISTENT SNAPSHOT` gives all pages one repeatable
/// read view. Dropping the session always returns the connection to the pool:
/// the open transaction is rolled back first, synchronously when the drop
/// happens off a runtime thread and via a spawned cleanup otherwise. That
/// makes finish, cancel, and error paths release identically without requiring
/// every caller to remember an explicit close.
pub struct ExportSnapshotSession {
    connection: Option<PoolConnection<MySql>>,
    runtime: tokio::runtime::Handle,
}

impl Drop for ExportSnapshotSession {
    fn drop(&mut self) {
        let Some(mut connection) = self.connection.take() else {
            return;
        };
        let runtime = self.runtime.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            runtime.spawn(async move {
                let _ = sqlx::query(EXPORT_SNAPSHOT_ROLLBACK)
                    .execute(&mut *connection)
                    .await;
            });
        } else {
            runtime.block_on(async {
                let _ = sqlx::query(EXPORT_SNAPSHOT_ROLLBACK)
                    .execute(&mut *connection)
                    .await;
            });
        }
    }
}

impl ExportSnapshotSession {
    #[allow(clippy::too_many_arguments)]
    async fn fetch_page(
        &mut self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &TableExportRequest,
        diagnostics: &DiagnosticsRecorder,
        query_timeout: Duration,
    ) -> Result<TableExportPage, ConnectorError> {
        validate_identifier(database, "database")?;
        validate_identifier(table, "table")?;
        validate_export_request(request)?;
        let connection = self
            .connection
            .as_mut()
            .ok_or(ConnectorError::ConnectionFailed {
                operation: "export snapshot page",
            })?;
        fetch_export_page_rows(
            connection,
            database,
            table,
            columns,
            primary_key_columns,
            request,
            FetchedMetadataTiming {
                connection_acquire_ms: 0,
                metadata_ms: 0,
                metadata_query_count: 0,
            },
            diagnostics,
            query_timeout,
        )
        .await
    }
}

impl MySqlExplorer {
    /// Starts one repeatable read view on a pinned connection.
    ///
    /// `Ok(None)` means a snapshot is unavailable (for example a non-InnoDB
    /// table silently ignores `WITH CONSISTENT SNAPSHOT`, reported through
    /// `@@warning_count`, or the server rejects the statement). The caller then
    /// continues with the ordinary per-page export. Real connection failures
    /// stay errors so they are not mistaken for a benign fallback.
    ///
    /// # Errors
    ///
    /// Returns a connection or timeout error when the pinned connection cannot
    /// be acquired. An unsupported or rejected snapshot returns `Ok(None)`.
    pub async fn begin_export_snapshot(
        &self,
    ) -> Result<Option<ExportSnapshotSession>, ConnectorError> {
        let mut connection = tokio::time::timeout(self.query_timeout, self.pool.acquire())
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "acquire connection",
            })?
            .map_err(|error| map_acquire_error(&self.pool, &error, "acquire connection"))?;
        // `START TRANSACTION ... WITH CONSISTENT SNAPSHOT` and `@@warning_count`
        // are rejected by MySQL's prepared-statement protocol (ER_UNSUPPORTED_PS),
        // so both must run as raw text-protocol statements.
        if sqlx::raw_sql(EXPORT_SNAPSHOT_START)
            .execute(&mut *connection)
            .await
            .is_err()
        {
            return Ok(None);
        }
        // `@@warning_count` is BIGINT UNSIGNED in MySQL.
        let warnings: u64 = sqlx::raw_sql(EXPORT_SNAPSHOT_WARNINGS)
            .fetch_one(&mut *connection)
            .await
            .and_then(|row| row.try_get(0))
            .unwrap_or(1);
        if warnings > 0 {
            let _ = sqlx::query(EXPORT_SNAPSHOT_ROLLBACK)
                .execute(&mut *connection)
                .await;
            return Ok(None);
        }
        Ok(Some(ExportSnapshotSession {
            connection: Some(connection),
            runtime: tokio::runtime::Handle::current(),
        }))
    }

    /// Fetches one export page on the connection pinned by `session`.
    ///
    /// # Errors
    ///
    /// Returns the same validation, query, decode, and timeout errors as the
    /// ordinary export page path.
    pub async fn fetch_export_page_in_snapshot(
        &self,
        session: &mut ExportSnapshotSession,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &TableExportRequest,
    ) -> Result<TableExportPage, ConnectorError> {
        session
            .fetch_page(
                database,
                table,
                columns,
                primary_key_columns,
                request,
                &self.diagnostics,
                self.query_timeout,
            )
            .await
    }
}

/// Renders the last row's primary-key cells as the next page's cursor.
///
/// The cursor is ordered exactly as the key ordering is, so a composite key
/// resumes in the same sequence the previous page ended in.
fn export_cursor_for_last_row(
    row: &[TableCellValue],
    cursor_column_indexes: &[(usize, String)],
) -> Result<Vec<my_dbms_domain::PrimaryKeyValue>, ConnectorError> {
    cursor_column_indexes
        .iter()
        .map(|(index, column)| {
            let value = cell_cursor_text(
                row.get(*index)
                    .ok_or(ConnectorError::InvalidBrowseRequest)?,
            )?;
            Ok(my_dbms_domain::PrimaryKeyValue {
                column: column.clone(),
                value,
            })
        })
        .collect()
}

/// One primary-key cell as the text form used both by an export cursor and by
/// the existing cell-edit and row-delete identity, so a row an export resumed
/// past is exactly the row a later edit addresses.
fn cell_cursor_text(cell: &TableCellValue) -> Result<String, ConnectorError> {
    match cell {
        TableCellValue::Null => Err(ConnectorError::InvalidBrowseRequest),
        TableCellValue::Boolean(inner) => Ok(i64::from(*inner).to_string()),
        TableCellValue::SignedInteger(inner) => Ok(inner.to_string()),
        TableCellValue::UnsignedInteger(inner) => Ok(inner.to_string()),
        TableCellValue::FloatingPoint(inner) => Ok(inner.to_string()),
        TableCellValue::Decimal(inner)
        | TableCellValue::Date(inner)
        | TableCellValue::DateTime(inner)
        | TableCellValue::Time(inner) => Ok(inner.clone()),
        TableCellValue::Text { value, .. } | TableCellValue::Json { value, .. } => {
            Ok(value.clone())
        }
        TableCellValue::Bytes { value, .. } => Ok(bytes_cursor_text(value)),
    }
}

/// Hex-encodes a binary cell for the text-based row identity form. This is not
/// used for keyset paging: a binary key column makes `export_cursor_columns`
/// fall back to offset paging, because `MySQL` would compare these hex bytes
/// against the column's raw bytes and get the wrong lower bound.
fn bytes_cursor_text(value: &[u8]) -> String {
    let mut encoded = String::with_capacity(value.len() * 2);
    for byte in value {
        use std::fmt::Write;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

/// Puts one freshly opened connection into a read-only transaction scope.
///
/// `MySQL` reads `transaction_read_only` as the default access mode for every
/// subsequent transaction on that connection, so a statement that slips past the
/// query validator still cannot commit. Failures propagate: sqlx discards the
/// connection, and an unpoliced session must never reach a caller.
fn apply_read_only_session<'connection>(
    connection: &'connection mut MySqlConnection,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'connection>,
> {
    // The explicit lifetime is what `after_connect` requires: it takes a
    // higher-ranked closure whose returned future is tied to the borrowed
    // connection, and naming the lifetime here is the only way to build that
    // future. `sqlx::query` is used rather than `sqlx::raw_sql` because the
    // latter's `String`-lifetime bound defeats that inference.
    Box::pin(async move {
        sqlx::query(READ_ONLY_SESSION_SETUP)
            .execute(connection)
            .await?;
        Ok(())
    })
}

/// Whether one pooled connection is old enough at the idle queue to warrant a
/// liveness ping. Back-to-back acquisitions are always below the threshold.
#[cfg(test)]
fn should_liveness_ping(idle_for: Duration) -> bool {
    idle_for >= LIVENESS_PING_IDLE_THRESHOLD
}

/// Runs `ping` only for idle-enough connections. Returning `true` keeps the
/// connection; `false` tells sqlx to replace just that connection. The probe
/// is injected so the zero-ping hot path is unit-testable without a server.
async fn liveness_probe<F, Fut>(idle_for: Duration, threshold: Duration, ping: F) -> bool
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = bool>,
{
    if idle_for < threshold {
        return true;
    }
    ping().await
}

/// A ping succeeds only when the query itself succeeded inside the deadline.
/// A fast SQL error (dead socket) is just as much a failure as a timeout.
fn ping_succeeded<T>(
    outcome: &Result<Result<T, sqlx::Error>, tokio::time::error::Elapsed>,
) -> bool {
    matches!(outcome, Ok(Ok(_)))
}

async fn ping_connection(connection: &mut MySqlConnection) -> bool {
    ping_succeeded(
        &tokio::time::timeout(
            LIVENESS_PING_TIMEOUT,
            sqlx::query("SELECT 1").execute(&mut *connection),
        )
        .await,
    )
}

/// `before_acquire` hook: ping a stale idle connection under a short timeout.
/// A failure returns `Ok(false)` so sqlx discards and replaces that one
/// connection — pool hygiene only, never a profile reconnect.
fn before_acquire_liveness_with_threshold<'connection>(
    connection: &'connection mut MySqlConnection,
    metadata: &PoolConnectionMetadata,
    threshold: Duration,
) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, sqlx::Error>> + Send + 'connection>> {
    let idle_for = metadata.idle_for;
    Box::pin(async move {
        Ok(liveness_probe(idle_for, threshold, || async {
            ping_connection(connection).await
        })
        .await)
    })
}

fn complete_diagnostic<T, F>(
    diagnostics: &DiagnosticsRecorder,
    span: Option<diagnostics::DiagnosticSpan>,
    result: Result<T, ConnectorError>,
    details: F,
) -> Result<T, ConnectorError>
where
    F: FnOnce(&T) -> DiagnosticDetails,
{
    if let Some(span) = span {
        let (outcome, error_kind) = match &result {
            Ok(_) => (DiagnosticOutcome::Success, None),
            Err(error) => (
                diagnostic_outcome(error),
                Some(diagnostic_error_kind(error)),
            ),
        };
        let details = result
            .as_ref()
            .map_or_else(|_| DiagnosticDetails::default(), details);
        diagnostics.finish(span, outcome, error_kind, details);
    }
    result
}

fn diagnostic_outcome(error: &ConnectorError) -> DiagnosticOutcome {
    if matches!(error, ConnectorError::OperationTimedOut { .. }) {
        DiagnosticOutcome::Timeout
    } else {
        DiagnosticOutcome::Error
    }
}

const fn diagnostic_error_kind(error: &ConnectorError) -> &'static str {
    match error {
        ConnectorError::InvalidIdentifier { .. } => "invalid_identifier",
        ConnectorError::BoundExceeded { .. } => "bound_exceeded",
        ConnectorError::InvalidBrowseRequest => "invalid_browse_request",
        ConnectorError::DatabaseOperation { operation }
        | ConnectorError::ConnectionFailed { operation }
        | ConnectorError::OperationTimedOut { operation }
        | ConnectorError::UnsupportedOperation { operation } => operation,
        ConnectorError::TableHasNoColumns => "table_has_no_columns",
        ConnectorError::ReadOnly => "read_only",
        ConnectorError::InvalidCellUpdate => "invalid_cell_update",
        ConnectorError::InvalidRowDelete => "invalid_row_delete",
        ConnectorError::TableHasNoPrimaryKey => "table_has_no_primary_key",
        ConnectorError::CellDecode => "cell_decode",
        ConnectorError::InvalidQuery => "invalid_query",
        ConnectorError::RowCountMismatch { .. } => "row_count_mismatch",
    }
}

fn mysql_connection_failure_kind(error: &sqlx::Error) -> &'static str {
    match error {
        sqlx::Error::Configuration(_) => "configuration",
        sqlx::Error::Io(error) => match error.kind() {
            ErrorKind::TimedOut => "network_timeout",
            ErrorKind::ConnectionRefused => "connection_refused",
            ErrorKind::NotFound => "host_not_found",
            ErrorKind::AddrNotAvailable => "network_unavailable",
            _ => "network",
        },
        sqlx::Error::Database(error) => {
            if let Some(mysql_error) = error.as_error().downcast_ref::<MySqlDatabaseError>() {
                return match mysql_error.number() {
                    1044 | 1130 => "authorization",
                    1045 => "authentication",
                    1040 => "server_busy",
                    2002 | 2003 => "connection_refused",
                    2005 => "host_not_found",
                    3159 => "tls_required",
                    _ => "database_rejected",
                };
            }
            match error.code().as_deref() {
                Some("08S01") => "network",
                Some("28000") => "authentication",
                _ => "database_rejected",
            }
        }
        sqlx::Error::Tls(_) => "tls",
        sqlx::Error::Protocol(_) => "protocol",
        sqlx::Error::PoolTimedOut => "pool_timeout",
        _ => "database_error",
    }
}

fn to_sqlx_tls_mode(mode: TlsMode) -> MySqlSslMode {
    match mode {
        TlsMode::Disabled => MySqlSslMode::Disabled,
        TlsMode::Preferred => MySqlSslMode::Preferred,
        TlsMode::Required => MySqlSslMode::Required,
    }
}

/// Builds the exact `MySQL` connection options a profile pool uses. The
/// one-off cancellation connection must share these options, or a server that
/// required TLS or timezone pinning for the pool would reject the cancellation.
pub(crate) fn mysql_connect_options(config: &ConnectionConfig) -> MySqlConnectOptions {
    MySqlConnectOptions::new()
        .host(&config.host)
        .port(config.port)
        .username(&config.username)
        .password(&config.password)
        .ssl_mode(to_sqlx_tls_mode(config.tls_mode))
        .statement_cache_capacity(STATEMENT_CACHE_CAPACITY)
        // Pin the session clock so TIMESTAMP values arrive as deterministic
        // UTC regardless of server defaults.
        .timezone(Some("+00:00".to_string()))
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
            .is_some_and(|value| value.chars().count() > MAX_FILTER_CHARACTERS)
            || filter
                .second_value
                .as_ref()
                .is_some_and(|value| value.chars().count() > MAX_FILTER_CHARACTERS);
        if value_too_long {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        let value_shape_is_valid = match filter.operator {
            FilterOperator::Contains
            | FilterOperator::DoesNotContain
            | FilterOperator::StartsWith
            | FilterOperator::DoesNotStartWith
            | FilterOperator::EndsWith
            | FilterOperator::DoesNotEndWith
            | FilterOperator::MatchesRegex
            | FilterOperator::DoesNotMatchRegex
            | FilterOperator::Equal
            | FilterOperator::NotEqual
            | FilterOperator::GreaterThan
            | FilterOperator::GreaterOrEqual
            | FilterOperator::LessThan
            | FilterOperator::LessOrEqual
            | FilterOperator::JsonContains
            | FilterOperator::JsonDoesNotContain
            | FilterOperator::HasJsonPath
            | FilterOperator::DoesNotHaveJsonPath => {
                filter.value.is_some() && filter.second_value.is_none()
            }
            FilterOperator::In | FilterOperator::NotIn => {
                filter.second_value.is_none() && filter.value.as_deref().is_some_and(valid_in_list)
            }
            FilterOperator::Between | FilterOperator::NotBetween => {
                filter.value.is_some() && filter.second_value.is_some()
            }
            FilterOperator::IsEmpty
            | FilterOperator::IsNotEmpty
            | FilterOperator::IsTrue
            | FilterOperator::IsFalse
            | FilterOperator::IsNull
            | FilterOperator::IsNotNull => filter.value.is_none() && filter.second_value.is_none(),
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
const HEURISTIC_SORT_CANDIDATES: [&str; 6] = [
    "eventtime",
    "timecreated",
    "createdat",
    "createdtime",
    "createdon",
    "ts",
];

/// Read-statement keywords accepted for ad-hoc queries on a read-only
/// profile. Everything else, including writes and utility statements, is
/// rejected before any database work happens. Read-write profiles skip this
/// allowlist entirely (see `validate_query_statement`): any single statement
/// the server accepts may run, except `USE`.
const ALLOWED_QUERY_KEYWORDS: [&str; 7] = [
    "select", "with", "show", "describe", "desc", "explain", "table",
];

/// Statement types that change schema, data, or server state at parenthesis
/// depth zero. Shared by the `WITH` handoff check and the `EXPLAIN`/`DESCRIBE`/
/// `DESC` target check: `ANALYZE` really runs its target, so a write there is a
/// write and must be judged by the same set.
const WRITE_KEYWORDS: [&str; 24] = [
    "insert",
    "update",
    "delete",
    "replace",
    "truncate",
    "alter",
    "drop",
    "create",
    "rename",
    "grant",
    "revoke",
    "load",
    "call",
    "do",
    "handler",
    "prepare",
    "execute",
    "deallocate",
    "import",
    "lock",
    "unlock",
    "optimize",
    "repair",
    "set",
];

fn validate_query_request(
    request: &QueryRequest,
    access_mode: AccessMode,
) -> Result<(), ConnectorError> {
    validate_bound("query row limit", request.row_limit, MAX_QUERY_ROWS)?;
    if request.sql.chars().count() > MAX_QUERY_TEXT_CHARACTERS {
        return Err(ConnectorError::InvalidQuery);
    }
    validate_query_statement(&request.sql, access_mode)
}

/// Validates that the text is exactly one statement. Comment stripping
/// and semicolon detection are quote-aware so string literals containing
/// `--`, `#`, or `;` neither bypass nor break validation.
///
/// `access_mode` is the profile's own policy and is enforced in addition to
/// the statement-shape checks. A read-only profile additionally rejects
/// everything outside the read allowlist above (plus the three shapes that
/// survive comment stripping and keyword checks yet still change server
/// state when `MySQL` executes them). A read-write profile may run any
/// single statement the server accepts — `SELECT`, `EXPLAIN` (including
/// `EXPLAIN ANALYZE`), `ANALYZE TABLE`, writes, and DDL alike — except
/// `USE`: the database context is owned by the tab and every operation
/// re-issues it, so a session-scoped `USE` on a shared pooled connection
/// would only fight the UI. Server-side privileges remain the final
/// boundary in both modes.
fn validate_query_statement(sql: &str, access_mode: AccessMode) -> Result<(), ConnectorError> {
    let scanned = scan_read_statement(sql).ok_or(ConnectorError::InvalidQuery)?;
    if access_mode != AccessMode::ReadOnly {
        let first_word =
            first_word_of(scanned.statement.trim()).ok_or(ConnectorError::InvalidQuery)?;
        if first_word == "use" {
            return Err(ConnectorError::InvalidQuery);
        }
        return Ok(());
    }
    if !read_only_statement_shape_ok(&scanned) {
        return Err(ConnectorError::InvalidQuery);
    }
    Ok(())
}

/// Extracts the leading ASCII-alphabetic word of an already trimmed statement.
fn first_word_of(trimmed: &str) -> Option<String> {
    trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
}

/// The statement-shape half of the read-only policy, shared verbatim by
/// [`validate_query_statement`] and [`query_is_read_only`] so the two can never
/// disagree about which statements count as reads.
fn read_only_statement_shape_ok(scanned: &ScannedStatement) -> bool {
    let trimmed = scanned.statement.trim();
    let Some(first_word) = first_word_of(trimmed) else {
        return false;
    };
    if !ALLOWED_QUERY_KEYWORDS.contains(&first_word.as_str()) {
        return false;
    }
    // `/*! … */` is a version comment: stripping it would leave the checker
    // reading text the server never sees, so the statement it approves is not
    // the statement that runs. Refuse the comment instead of guessing.
    if scanned.has_executable_comment {
        return false;
    }
    // `SELECT … INTO OUTFILE` / `INTO DUMPFILE` writes a server-side file. The
    // statement is otherwise a legitimate read, so only the export tail is
    // refused.
    if has_into_outfile(trimmed) {
        return false;
    }
    // `EXPLAIN ANALYZE` executes its target, so an `EXPLAIN [ANALYZE] <write>`
    // is a write despite beginning with a read keyword.
    if explain_analysis_writes(trimmed) {
        return false;
    }
    // `WITH` may introduce the common table expressions and then hand the
    // statement off to any statement type, so a leading `WITH` alone proves
    // nothing about what runs.
    if first_word == "with" && has_top_level_write_statement(trimmed) {
        return false;
    }
    true
}

/// Reports whether one statement is a read by the exact same single-statement
/// policy used for read-only profiles, independent of the profile's own access
/// mode. `EXPLAIN ANALYZE` is offered only for these statements: `MySQL` executes
/// the target of `ANALYZE`, so a read-write profile is not permission to analyze
/// a `UPDATE`/`DELETE`. Unparseable or multi-statement text reports false.
#[must_use]
pub fn query_is_read_only(sql: &str) -> bool {
    let Some(scanned) = scan_read_statement(sql) else {
        return false;
    };
    read_only_statement_shape_ok(&scanned)
}

/// Whether a validated statement is a read-only `EXPLAIN`/`DESCRIBE` plan.
///
/// `MySQL` reports zero result columns for these at `COM_STMT_PREPARE` time,
/// so the prepared describe path cannot see the plan. They must be executed
/// as raw `COM_QUERY` and decoded from the returned rows instead of falling
/// through to the write-status path. A plan whose target writes (for example
/// `EXPLAIN ANALYZE UPDATE`) is excluded by the same read-shape policy that
/// guards read-only profiles.
#[must_use]
fn query_is_plan_statement(sql: &str) -> bool {
    let Some(scanned) = scan_read_statement(sql) else {
        return false;
    };
    let is_plan_keyword = matches!(
        first_word_of(scanned.statement.trim()).as_deref(),
        Some("explain" | "describe" | "desc")
    );
    is_plan_keyword && read_only_statement_shape_ok(&scanned)
}

/// Reports whether one validated statement may have changed schema or data,
/// so callers can drop database-scoped caches after it succeeds. Anything
/// outside the read shape — including a `WITH` body that hands off to a write,
/// or an `EXPLAIN [ANALYZE]` whose target is a write — counts as a possible
/// write. Unparseable text reports false: it can never have run successfully.
#[must_use]
pub fn query_may_write(sql: &str) -> bool {
    let Some(scanned) = scan_read_statement(sql) else {
        return false;
    };
    let trimmed = scanned.statement.trim();
    let Some(first_word) = trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|word| !word.is_empty())
    else {
        return false;
    };
    if !ALLOWED_QUERY_KEYWORDS.contains(&first_word.to_ascii_lowercase().as_str()) {
        return true;
    }
    if explain_analysis_writes(trimmed) {
        return true;
    }
    first_word.eq_ignore_ascii_case("with") && has_top_level_write_statement(trimmed)
}

/// Preview bound for one ad-hoc statement's result cells.
///
/// `EXPLAIN FORMAT=JSON` emits one large JSON document per row; the ordinary
/// grid cell bound would cut it mid-object and make strict plan parsing fail.
/// Only statements whose first word is `explain` get the wider bounded preview,
/// and `truncated` is still reported when the plan exceeds it.
#[must_use]
pub fn query_result_preview_limit(sql: &str) -> u32 {
    let Some(scanned) = scan_read_statement(sql) else {
        return MAX_PREVIEW_CHARACTERS;
    };
    if first_word_of(scanned.statement.trim()).as_deref() == Some("explain") {
        MAX_EXPLAIN_PREVIEW_CHARACTERS
    } else {
        MAX_PREVIEW_CHARACTERS
    }
}

/// The single table a statement certainly writes, when that can be proven from
/// the statement text alone.
///
/// Only the plain single-target DML forms are recognized: `INSERT [IGNORE]
/// INTO t`, `REPLACE [IGNORE] INTO t`, `UPDATE t` and `DELETE FROM t`. A bare
/// unqualified table name is required. Everything else — DDL, `WITH`,
/// multi-table `UPDATE`/`DELETE`, qualified names, executable comments,
/// multi-statement text, or anything unparsed — returns `None` so the caller
/// falls back to whole-database invalidation. Returning a wrong table would
/// leave a retained grid stale, which is worse than one extra reload.
#[must_use]
pub fn write_touched_tables(sql: &str) -> Option<Vec<String>> {
    let scanned = scan_read_statement(sql)?;
    if scanned.has_executable_comment {
        return None;
    }
    let mut tokens = scanned.statement.split_whitespace();
    let verb = tokens.next()?.to_ascii_lowercase();
    skip_dml_modifiers(&mut tokens);
    match verb.as_str() {
        "insert" | "replace" => {
            if !tokens
                .next()
                .is_some_and(|next| next.eq_ignore_ascii_case("into"))
            {
                return None;
            }
        }
        "update" => {}
        "delete" => {
            if !tokens
                .next()
                .is_some_and(|next| next.eq_ignore_ascii_case("from"))
            {
                return None;
            }
        }
        _ => return None,
    }
    let table = plain_table_name(tokens.next()?)?;
    // `UPDATE t1 JOIN t2 ...` writes more than `t1`; `DELETE FROM t1 USING ...`
    // still has a single target, so `USING` is not a multi-table write here.
    if verb == "update"
        && tokens.next().is_some_and(|next| {
            let next = next.to_ascii_lowercase();
            next.starts_with(',')
                || matches!(
                    next.as_str(),
                    "join" | "inner" | "left" | "right" | "cross" | "natural" | "straight_join"
                )
        })
    {
        return None;
    }
    Some(vec![table])
}

/// Recognized `MySQL` DML modifiers that may appear between the verb and the
/// structural keyword or table name. Consuming them prevents a modifier such
/// as `IGNORE` in `UPDATE IGNORE t` from being mistaken for the table name.
const DML_MODIFIERS: [&str; 5] = [
    "low_priority",
    "ignore",
    "high_priority",
    "delayed",
    "quick",
];

fn skip_dml_modifiers(tokens: &mut std::str::SplitWhitespace<'_>) {
    while let Some(next) = tokens.clone().next() {
        if DML_MODIFIERS.contains(&next.to_ascii_lowercase().as_str()) {
            let _ = tokens.next();
        } else {
            break;
        }
    }
}

fn plain_table_name(token: &str) -> Option<String> {
    if token.starts_with('`') && token.ends_with('`') && token.len() > 2 {
        let inner = &token[1..token.len() - 1];
        return (is_plain_identifier(inner)).then(|| inner.to_owned());
    }
    is_plain_identifier(token).then(|| token.to_owned())
}

fn is_plain_identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Schema-definition verbs. `COMMIT`/`ROLLBACK` and other transaction-control
/// statements are deliberately absent: the SQL console pins no session, so
/// they cannot change any pending transaction and need no invalidation.
const DDL_VERBS: [&str; 5] = ["create", "alter", "drop", "truncate", "rename"];

/// Reports whether one statement is schema-definition (DDL) text. Reads, DML,
/// and transaction-control statements report false. Unparseable or
/// multi-statement text reports false.
#[must_use]
pub fn query_is_ddl(sql: &str) -> bool {
    let Some(scanned) = scan_read_statement(sql) else {
        return false;
    };
    let trimmed = scanned.statement.trim();
    let Some(first_word) = trimmed
        .split(|c: char| !c.is_ascii_alphabetic())
        .find(|word| !word.is_empty())
    else {
        return false;
    };
    DDL_VERBS.contains(&first_word.to_ascii_lowercase().as_str())
}

/// The single table a DDL statement certainly names, when that can be proven
/// from the statement text alone. Only the plain `ALTER/DROP/TRUNCATE/CREATE
/// TABLE <name>` forms with an unqualified name are recognized. Everything
/// else — views, indexes, routines, qualified names, multi-table DDL,
/// executable comments, or unparsed text — returns `None` so the caller falls
/// back to whole-database invalidation. Returning a wrong table would leave
/// stale metadata, which is worse than one extra reload.
#[must_use]
pub fn ddl_touched_tables(sql: &str) -> Option<Vec<String>> {
    let scanned = scan_read_statement(sql)?;
    if scanned.has_executable_comment {
        return None;
    }
    let mut tokens = scanned.statement.split_whitespace();
    let verb = tokens.next()?.to_ascii_lowercase();
    if !matches!(verb.as_str(), "create" | "alter" | "drop" | "truncate") {
        return None;
    }
    if !tokens.next()?.eq_ignore_ascii_case("table") {
        return None;
    }
    let mut candidate = tokens.next()?;
    while matches!(
        candidate.to_ascii_lowercase().as_str(),
        "if" | "not" | "exists"
    ) {
        candidate = tokens.next()?;
    }
    Some(vec![plain_table_name(candidate)?])
}

// ---------------------------------------------------------------------------
// EXPLAIN FORMAT=JSON plan model.
//
// A bounded, typed projection of MySQL's JSON plan for the collapsible plan
// view. Parsing lives here (not in the FFI) because serde_json is already a
// connector dependency. Nothing here is durable; the plan is rebuilt on every
// explicit Explain action.
// ---------------------------------------------------------------------------

/// Hard ceiling on projected plan nodes. Deep or pathological plans are
/// truncated rather than rendering an unbounded tree.
pub const MAX_EXPLAIN_NODES: usize = 256;

/// Keep optimizer-provided labels and predicates bounded before they reach the
/// UI. The complete EXPLAIN cell is bounded separately, but one JSON property
/// can otherwise dominate a node's rendered detail.
const MAX_EXPLAIN_DETAIL_CHARS: usize = 1_024;

/// One node of an EXPLAIN plan. `estimated_*` come from the optimizer;
/// `actual_*` are present only for `EXPLAIN ANALYZE`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExplainPlanNode {
    pub id: u64,
    pub operation: String,
    /// Table name, access type, index, and other short qualifiers.
    pub detail: Option<String>,
    pub estimated_cost: Option<f64>,
    pub estimated_rows: Option<f64>,
    pub actual_rows: Option<u64>,
    pub actual_time_ms: Option<f64>,
    pub children: Vec<ExplainPlanNode>,
}

/// A bounded plan tree. `truncated` reports that [`MAX_EXPLAIN_NODES`] was hit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExplainPlan {
    pub root: Option<ExplainPlanNode>,
    pub node_count: usize,
    pub truncated: bool,
    pub analyze: bool,
}

/// JSON object keys that carry a nested plan step. Other keys are metadata and
/// are read by [`describe_explain_node`] instead of becoming child nodes.
const EXPLAIN_CHILD_KEYS: [&str; 18] = [
    "query_block",
    "table",
    "nested_loop",
    "ordering_operation",
    "grouping_operation",
    "duplicates_removal",
    "union_result",
    "query_specification",
    "subqueries",
    "subquery",
    "materialized_from_subquery",
    "derived",
    "table_function",
    "window_clause",
    "insert",
    "update",
    "delete",
    "replace",
];

struct ExplainCursor {
    next_id: u64,
    count: usize,
    truncated: bool,
    analyze: bool,
}

/// Parses one bounded `EXPLAIN FORMAT=JSON` document into a typed tree.
/// Valid JSON with an unexpected shape yields an empty plan.
///
/// # Errors
///
/// Returns the `serde_json` error text when `json` is malformed or truncated.
pub fn parse_explain_plan(json: &str, analyze: bool) -> Result<ExplainPlan, String> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let mut cursor = ExplainCursor {
        next_id: 1,
        count: 0,
        truncated: false,
        analyze,
    };
    let root = cursor.node_from(None, &value);
    Ok(ExplainPlan {
        root,
        node_count: cursor.count,
        truncated: cursor.truncated,
        analyze,
    })
}

impl ExplainCursor {
    fn node_from(
        &mut self,
        key_hint: Option<&str>,
        value: &serde_json::Value,
    ) -> Option<ExplainPlanNode> {
        if self.count >= MAX_EXPLAIN_NODES {
            self.truncated = true;
            return None;
        }
        match value {
            serde_json::Value::Object(object) => {
                self.count += 1;
                let id = self.next_id;
                self.next_id += 1;
                let (operation, detail) = describe_explain_node(key_hint, object);
                let mut node = ExplainPlanNode {
                    id,
                    operation,
                    detail,
                    estimated_cost: explain_cost(object),
                    estimated_rows: explain_rows(object),
                    actual_rows: if self.analyze {
                        explain_actual_rows(object)
                    } else {
                        None
                    },
                    actual_time_ms: if self.analyze {
                        explain_actual_time(object)
                    } else {
                        None
                    },
                    children: Vec::new(),
                };
                for (key, child) in object {
                    if EXPLAIN_CHILD_KEYS.contains(&key.as_str()) {
                        if let Some(child) = self.node_from(Some(key), child) {
                            node.children.push(child);
                        }
                    }
                }
                Some(node)
            }
            serde_json::Value::Array(items) => {
                self.count += 1;
                let id = self.next_id;
                self.next_id += 1;
                let mut node = ExplainPlanNode {
                    id,
                    operation: explain_operation_label(key_hint),
                    ..ExplainPlanNode::default()
                };
                for item in items {
                    // Array elements such as `nested_loop: [{ table: {...} }]`
                    // are usually single-key wrappers. Unwrap them so the tree
                    // shows the TABLE directly under the NESTED LOOP node.
                    let unwrapped = match item.as_object() {
                        Some(object) if object.len() == 1 => {
                            let (key, value) = object.iter().next().expect("single key");
                            if EXPLAIN_CHILD_KEYS.contains(&key.as_str()) {
                                self.node_from(Some(key), value)
                            } else {
                                self.node_from(key_hint, item)
                            }
                        }
                        _ => self.node_from(key_hint, item),
                    };
                    if let Some(child) = unwrapped {
                        node.children.push(child);
                    }
                }
                Some(node)
            }
            _ => None,
        }
    }
}

fn explain_operation_label(key_hint: Option<&str>) -> String {
    key_hint.map_or_else(
        || "PLAN".into(),
        |key| key.replace('_', " ").to_ascii_uppercase(),
    )
}

fn describe_explain_node(
    key_hint: Option<&str>,
    object: &serde_json::Map<String, serde_json::Value>,
) -> (String, Option<String>) {
    let operation = explain_operation_label(key_hint);
    let mut qualifiers = Vec::new();
    let mut evidence = Vec::new();
    for key in ["table_name", "access_type", "key", "id", "select_id"] {
        if let Some(value) = object.get(key) {
            if key == "key"
                && value.is_null()
                && object
                    .get("access_type")
                    .is_some_and(|access| !access.is_null())
            {
                qualifiers.push("key: none".to_owned());
                continue;
            }
            let text = match value {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => continue,
            };
            if !text.is_empty() {
                qualifiers.push(text);
            }
        }
    }
    if let Some(key_parts) = explain_string_list(object.get("used_key_parts")) {
        evidence.push(format!("Key parts: {key_parts}"));
    }
    if let Some(possible_keys) = explain_string_list(object.get("possible_keys")) {
        evidence.push(format!("Possible keys: {possible_keys}"));
    }
    if explain_flag(object.get("using_filesort")) {
        qualifiers.push("Using filesort".to_owned());
    }
    if explain_flag(object.get("using_temporary_table")) {
        qualifiers.push("Using temporary".to_owned());
    }
    if let Some(join_buffer) = object.get("using_join_buffer").and_then(explain_text) {
        let join_buffer = join_buffer.trim();
        if !join_buffer.is_empty() && !join_buffer.eq_ignore_ascii_case("no") {
            qualifiers.push(format!("Using join buffer ({join_buffer})"));
        }
    }
    if explain_flag(object.get("using_index")) {
        evidence.push("Using index (covering access)".to_owned());
    }
    if explain_flag(object.get("using_index_condition")) {
        evidence.push("Using index condition pushdown".to_owned());
    }
    if let Some(rows) = object
        .get("rows_examined_per_scan")
        .and_then(explain_number)
    {
        evidence.push(format!("Estimated rows examined per scan: {rows}"));
    }
    if let Some(condition) = object.get("attached_condition").and_then(explain_text) {
        let condition = condition.trim();
        if !condition.is_empty() {
            evidence.push(format!("Attached condition: {condition}"));
        }
    }
    if let Some(condition) = object.get("index_condition").and_then(explain_text) {
        let condition = condition.trim();
        if !condition.is_empty() {
            evidence.push(format!("Index condition: {condition}"));
        }
    }
    if let Some(filtered) = object.get("filtered").and_then(explain_number) {
        qualifiers.push(format!("filtered: {filtered}%"));
    }
    let mut combined = qualifiers.join(" · ");
    if !evidence.is_empty() {
        combined.push('\n');
        combined.push_str(&evidence.join(" · "));
    }
    let detail = (!combined.is_empty()).then(|| bounded_explain_detail(&combined));
    (operation, detail)
}

fn explain_flag(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::String(text)) => {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes"
            )
        }
        Some(serde_json::Value::Number(number)) => number.as_f64().is_some_and(|n| n > 0.0),
        _ => false,
    }
}

fn explain_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn explain_string_list(value: Option<&serde_json::Value>) -> Option<String> {
    let values = value?.as_array()?;
    let items = values
        .iter()
        .filter_map(explain_text)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>();
    (!items.is_empty()).then(|| items.join(", "))
}

fn bounded_explain_detail(value: &str) -> String {
    value.chars().take(MAX_EXPLAIN_DETAIL_CHARS).collect()
}

fn explain_number(value: &serde_json::Value) -> Option<f64> {
    match value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn explain_cost(object: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
    object
        .get("cost_info")
        .and_then(|cost| {
            cost.get("query_cost")
                .or_else(|| cost.get("prefix_cost"))
                .or_else(|| cost.get("read_cost"))
        })
        .and_then(explain_number)
}

fn explain_rows(object: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
    for key in ["rows_produced_per_join", "rows", "estimated_rows"] {
        if let Some(rows) = object.get(key).and_then(explain_number) {
            return Some(rows);
        }
    }
    None
}

fn explain_actual_rows(object: &serde_json::Map<String, serde_json::Value>) -> Option<u64> {
    match object.get("actual_rows")? {
        serde_json::Value::Number(number) => number.as_u64(),
        serde_json::Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn explain_actual_time(object: &serde_json::Map<String, serde_json::Value>) -> Option<f64> {
    let Some(value) = object.get("actual_time") else {
        return object.get("actual_time_ms").and_then(explain_number);
    };
    let text = match value {
        serde_json::Value::String(text) => text.trim().to_ascii_lowercase(),
        other => return explain_number(other),
    };
    let split = text
        .find(|character: char| character.is_alphabetic() || character.is_whitespace())
        .unwrap_or(text.len());
    let amount: f64 = text[..split].trim().parse().ok()?;
    let unit = text[split..].trim();
    let milliseconds = match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => amount * 1000.0,
        "us" | "µs" | "microsecond" | "microseconds" => amount / 1000.0,
        _ => amount,
    };
    Some(milliseconds)
}

/// Detects `INTO OUTFILE` / `INTO DUMPFILE` outside quotes, which `MySQL`
/// accepts anywhere a trailing export clause may appear, including after a
/// `WITH` body. Every other `INTO` form (a user variable) is left alone.
fn has_into_outfile(sql: &str) -> bool {
    let mut previous: Option<String> = None;
    for (word, _) in outside_quote_words(sql) {
        if previous.as_deref() == Some("into") && (word == "outfile" || word == "dumpfile") {
            return true;
        }
        previous = Some(word);
    }
    false
}

/// Reports whether a `WITH`-led statement reduces to a write at parenthesis
/// depth zero. Depth zero is exactly where a `WITH` body's closing parenthesis
/// hands control back to the statement's own leading keyword, so ordinary
/// reads inside the CTEs are ignored while `WITH … UPDATE` is not.
fn has_top_level_write_statement(sql: &str) -> bool {
    outside_quote_words(sql)
        .into_iter()
        .any(|(word, depth)| depth == 0 && WRITE_KEYWORDS.contains(&word.as_str()))
}

/// Reports whether an `EXPLAIN`/`DESCRIBE`/`DESC [ANALYZE]` statement targets
/// a write. `DESCRIBE` and `DESC` are exact `MySQL` synonyms of `EXPLAIN`, and
/// `ANALYZE` really executes its target, so a write there is a write no matter
/// which of the three leading keywords introduced it. Write-shaped identifiers
/// deeper in an otherwise read query must not turn that read into a write.
fn explain_analysis_writes(sql: &str) -> bool {
    let mut words = outside_quote_words(sql)
        .into_iter()
        .filter_map(|(word, depth)| (depth == 0).then_some(word));
    if !matches!(
        words.next().as_deref(),
        Some("explain" | "describe" | "desc")
    ) {
        return false;
    }
    let mut target = words.next();
    if target.as_deref() == Some("analyze") {
        target = words.next();
    }
    // `FORMAT = <format_name>` may sit between `ANALYZE` and the real target;
    // `=` is not a word token, so skipping the clause means dropping the
    // `format` and format-name tokens.
    if target.as_deref() == Some("format") {
        words.next();
        target = words.next();
    }
    match target.as_deref() {
        // `ANALYZE WITH … <stmt>` hands control to whatever statement follows
        // the CTEs, so reuse the depth-zero `WITH` check on the full text.
        Some("with") => has_top_level_write_statement(sql),
        Some(word) => WRITE_KEYWORDS.contains(&word),
        None => false,
    }
}

/// Tokenizes `sql` into lowercase alphanumeric words and `(` / `)` markers,
/// each tagged with the parenthesis depth it started at. Quoted and backticked
/// regions are skipped entirely, so a literal such as `'update'` never reads as
/// a keyword.
fn outside_quote_words(sql: &str) -> Vec<(String, i32)> {
    let mut words: Vec<(String, i32)> = Vec::new();
    let mut pending = String::new();
    let mut pending_depth = 0i32;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut characters = sql.chars().peekable();
    while let Some(character) = characters.next() {
        if let Some(open) = quote {
            if character == '\\' && open != '`' {
                characters.next();
            } else if character == open {
                if characters.peek() == Some(&open) {
                    characters.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match character {
            '\'' | '"' | '`' => quote = Some(character),
            '(' => {
                flush_pending_word(&mut pending, pending_depth, &mut words);
                depth += 1;
            }
            ')' => {
                flush_pending_word(&mut pending, pending_depth, &mut words);
                depth = (depth - 1).max(0);
            }
            // `_` and `$` belong to identifiers, so `outfile_total` must stay
            // one token rather than reading as the bare keyword `outfile`.
            character if character.is_ascii_alphanumeric() || matches!(character, '_' | '$') => {
                if pending_depth != depth && !pending.is_empty() {
                    flush_pending_word(&mut pending, pending_depth, &mut words);
                }
                if pending.is_empty() {
                    pending_depth = depth;
                }
                pending.push(character.to_ascii_lowercase());
            }
            _ => flush_pending_word(&mut pending, pending_depth, &mut words),
        }
    }
    flush_pending_word(&mut pending, pending_depth, &mut words);
    words
}

/// Pushes the word being accumulated, tagged with the depth it began at, so
/// callers can tell CTE-internal words from the ones that govern the whole
/// statement.
fn flush_pending_word(pending: &mut String, depth: i32, words: &mut Vec<(String, i32)>) {
    if pending.is_empty() {
        return;
    }
    words.push((core::mem::take(pending), depth));
}

/// Removes comments while tracking quote state, and rejects any statement
/// separator (`;`) outside quotes or comments unless only whitespace and
/// comments follow it. Returns the comment-free statement text.
///
/// The trailing-content check is a separate linear scan, not recursion: a
/// pasted wall of semicolons must cost one pass, not stack frames and
/// quadratic copies.
fn scan_read_statement(sql: &str) -> Option<ScannedStatement> {
    #[derive(PartialEq)]
    enum Quote {
        None,
        Single,
        Double,
        Backtick,
    }
    let mut cleaned = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut quote = Quote::None;
    let mut has_executable_comment = false;
    while let Some(c) = chars.next() {
        match quote {
            Quote::Single => {
                cleaned.push(c);
                if c == '\\' {
                    cleaned.extend(chars.next());
                } else if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        cleaned.push(chars.next()?);
                    } else {
                        quote = Quote::None;
                    }
                }
            }
            Quote::Double => {
                cleaned.push(c);
                if c == '\\' {
                    cleaned.extend(chars.next());
                } else if c == '"' {
                    quote = Quote::None;
                }
            }
            Quote::Backtick => {
                cleaned.push(c);
                if c == '`' {
                    if chars.peek() == Some(&'`') {
                        cleaned.push(chars.next()?);
                    } else {
                        quote = Quote::None;
                    }
                }
            }
            Quote::None => match c {
                '\'' => {
                    quote = Quote::Single;
                    cleaned.push(c);
                }
                '"' => {
                    quote = Quote::Double;
                    cleaned.push(c);
                }
                '`' => {
                    quote = Quote::Backtick;
                    cleaned.push(c);
                }
                '-' if chars.peek() == Some(&'-') => {
                    chars.next();
                    while chars.next_if(|&c| c != '\n').is_some() {}
                }
                '#' => while chars.next_if(|&c| c != '\n').is_some() {},
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    // `/*!` and its `/*+` optimizer-hint sibling reach the
                    // server inside a comment. The stripped text is therefore
                    // not the text that runs, so the caller is told rather than
                    // asked to trust the reduced statement.
                    if chars.peek() == Some(&'!') || chars.peek() == Some(&'+') {
                        has_executable_comment = true;
                    }
                    loop {
                        match chars.next() {
                            None => return None,
                            Some('*') if chars.peek() == Some(&'/') => {
                                chars.next();
                                break;
                            }
                            Some(_) => {}
                        }
                    }
                }
                ';' => {
                    // Only a trailing terminator is allowed; everything after
                    // it must be whitespace or comments. Quotes never qualify:
                    // even an empty string literal would be another statement.
                    let rest: String = chars.collect();
                    return if is_only_comments_and_whitespace(&rest) {
                        Some(ScannedStatement {
                            statement: cleaned,
                            has_executable_comment,
                        })
                    } else {
                        None
                    };
                }
                _ => cleaned.push(c),
            },
        }
    }
    (quote == Quote::None).then_some(ScannedStatement {
        statement: cleaned,
        has_executable_comment,
    })
}

/// One quote-aware pass over a candidate statement: the comment-free text plus
/// whether the original contained a server-executable comment.
struct ScannedStatement {
    statement: String,
    has_executable_comment: bool,
}

/// Reports whether `sql` contains nothing but whitespace and terminated
/// comments. Any other character — including a quoted section, which would be
/// a second statement's payload — disqualifies the remainder, so quote state
/// never needs tracking: a quote reached outside a comment rejects at once.
fn is_only_comments_and_whitespace(sql: &str) -> bool {
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' | '`' => return false,
            '-' if chars.peek() == Some(&'-') => {
                chars.next();
                while chars.next_if(|&c| c != '\n').is_some() {}
            }
            '#' => while chars.next_if(|&c| c != '\n').is_some() {},
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    if inner == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return false;
                }
            }
            _ if c.is_whitespace() => {}
            _ => return false,
        }
    }
    true
}

/// Builds the single-cell status page for an OK-packet statement (a write or
/// DDL): one `result` text column holding `OK, N rows affected …`. Row
/// pages and status pages share `TablePage`, so the grid, export, find, and
/// inspector all work unchanged.
fn write_status_page(
    rows_affected: u64,
    last_insert_id: u64,
    elapsed_ms: u64,
    row_limit: u32,
    connection_acquire_ms: u64,
    metadata_ms: u64,
) -> TablePage {
    let mut message = if rows_affected == 1 {
        "OK, 1 row affected".to_owned()
    } else {
        format!("OK, {rows_affected} rows affected")
    };
    if last_insert_id != 0 {
        write!(message, ", last insert id {last_insert_id}").expect("string push cannot fail");
    }
    write!(message, " ({elapsed_ms} ms)").expect("string push cannot fail");
    TablePage {
        columns: vec![ColumnDescription {
            name: "result".to_owned(),
            data_type: "text".to_owned(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }],
        rows: vec![vec![TableCellValue::Text {
            value: message,
            truncated: false,
        }]],
        offset: 0,
        page_size: row_limit,
        has_more: false,
        metrics: TableLoadMetrics {
            connection_acquire_ms,
            metadata_ms,
            query_decode_ms: elapsed_ms,
            metadata_query_count: 0,
            data_query_count: 1,
        },
        effective_sort: None,
    }
}

/// Builds browse-style column metadata from a prepared statement's result
/// columns. `SQLx` type names embed unsigned-ness ("INT UNSIGNED") and map onto
/// the same kind classifier used for information-schema column types.
fn result_column_description(column: &MySqlColumn) -> ColumnDescription {
    ColumnDescription {
        name: column.name().to_owned(),
        data_type: column.type_info().name().to_ascii_lowercase(),
        nullable: false,
        column_key: String::new(),
        is_auto_increment: false,
    }
}

fn normalize_column_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect()
}

/// Picks a reverse-chronological default sort by column-name heuristic, but
/// only for columns whose metadata confirms an index. Only exercised when the
/// caller supplied no explicit sort, no applicable default-sort-rule column,
/// and the table has no single auto-increment primary key column.
fn heuristic_default_sort(columns: &[ColumnDescription]) -> Option<TableSort> {
    HEURISTIC_SORT_CANDIDATES.iter().find_map(|candidate| {
        columns
            .iter()
            .find(|column| {
                !column.column_key.is_empty() && normalize_column_name(&column.name) == *candidate
            })
            .map(|column| TableSort {
                column: column.name.clone(),
                direction: SortDirection::Descending,
            })
    })
}

/// A single auto-increment primary key column is a reliable, already-indexed
/// proxy for insertion order, so it outranks the timestamp-name heuristic.
/// Composite primary keys are deliberately excluded: sorting by only one of
/// several key columns is not a meaningful "most recent first" order.
fn auto_increment_primary_key_sort(columns: &[ColumnDescription]) -> Option<TableSort> {
    let mut primary_key_columns = columns.iter().filter(|column| column.column_key == "PRI");
    let sole_primary_key = primary_key_columns.next()?;
    if primary_key_columns.next().is_some() {
        return None;
    }
    if !sole_primary_key.is_auto_increment {
        return None;
    }
    Some(TableSort {
        column: sole_primary_key.name.clone(),
        direction: SortDirection::Descending,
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
    if let Some(sort) = auto_increment_primary_key_sort(columns) {
        return Some(sort);
    }
    heuristic_default_sort(columns)
}

/// A substring/prefix scan has no usable index, so give the browse page three
/// times the configured query budget. Other filters keep the base budget.
fn effective_query_timeout(filters: &[TableFilter], query_timeout: Duration) -> Duration {
    let searching = filters.iter().any(|filter| {
        matches!(
            filter.operator,
            FilterOperator::Contains
                | FilterOperator::DoesNotContain
                | FilterOperator::StartsWith
                | FilterOperator::DoesNotStartWith
                | FilterOperator::EndsWith
                | FilterOperator::DoesNotEndWith
        )
    });
    if searching {
        query_timeout.saturating_mul(CONTAINS_QUERY_TIMEOUT_MULTIPLIER)
    } else {
        query_timeout
    }
}

/// The one budget shared by every wait on the count path. Derived from the
/// request filters once so the estimate, connection acquire, and exact count
/// cannot disagree: substring scans widen all three together, other filters
/// keep the short count base budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CountTimeout(Duration);

impl CountTimeout {
    fn for_filters(filters: &[TableFilter]) -> Self {
        Self(effective_query_timeout(filters, COUNT_QUERY_TIMEOUT))
    }

    async fn wait<T>(
        self,
        operation: &'static str,
        future: impl std::future::Future<Output = T>,
    ) -> Result<T, ConnectorError> {
        tokio::time::timeout(self.0, future)
            .await
            .map_err(|_| ConnectorError::OperationTimedOut { operation })
    }
}

fn table_page_query_timeout(request: &TableBrowseRequest, query_timeout: Duration) -> Duration {
    let budget = effective_query_timeout(&request.filters, query_timeout);
    // `sort` is the caller's explicit (or restored, previously explicit)
    // database sort. Connector-chosen default sorts stay on the ordinary
    // budget; a configured budget above the floor is preserved for sorts too.
    if request.sort.is_some() {
        budget.max(EXPLICIT_SORT_QUERY_TIMEOUT)
    } else {
        budget
    }
}

/// An export page moves whole rows, so the ordinary grid budget can expire on a
/// page of large values. The multiplier is a deliberate ceiling, not a default:
/// a caller still configures the base, and the export path only widens it.
fn export_page_query_timeout(query_timeout: Duration) -> Duration {
    query_timeout.saturating_mul(EXPORT_TIMEOUT_MULTIPLIER)
}

fn validate_visible_columns(columns: &[ColumnDescription]) -> Result<(), ConnectorError> {
    if columns.is_empty() {
        Err(ConnectorError::TableHasNoColumns)
    } else {
        Ok(())
    }
}

fn column_descriptions(
    rows: Vec<(String, String, String, String, String)>,
) -> Vec<ColumnDescription> {
    rows.into_iter()
        .map(
            |(name, data_type, nullable, column_key, extra)| ColumnDescription {
                name,
                data_type,
                nullable: nullable == "YES",
                column_key,
                is_auto_increment: extra.to_ascii_lowercase().contains("auto_increment"),
            },
        )
        .collect()
}

fn group_index_rows(
    rows: Vec<(String, String, i64, String, u32, Option<i64>)>,
) -> Vec<TableIndexDescription> {
    let mut indexes: Vec<TableIndexDescription> = Vec::new();
    for (name, column, non_unique, index_type, _sequence, cardinality) in rows {
        let is_primary = name.eq_ignore_ascii_case("PRIMARY");
        let is_unique = non_unique == 0;
        let cardinality = cardinality.and_then(|value| u64::try_from(value).ok());
        if let Some(index) = indexes.iter_mut().find(|index| index.name == name) {
            index.columns.push(column);
            if let Some(cardinality) = cardinality {
                let aggregated = match index.cardinality {
                    Some(existing) => existing.max(cardinality),
                    None => cardinality,
                };
                index.cardinality = Some(aggregated);
            }
        } else {
            indexes.push(TableIndexDescription {
                name,
                columns: vec![column],
                is_unique,
                is_primary,
                index_type,
                cardinality,
            });
        }
    }
    indexes
}

/// One raw `information_schema.tables` statistics row joined with its
/// collation's character set. Every field stays optional because views and
/// not-yet-analyzed tables report NULL.
type TableStatsRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<String>,
    Option<u64>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn table_stats_from_row(row: Option<TableStatsRow>) -> TableStats {
    row.map_or_else(
        || TableStats {
            engine: None,
            collation: None,
            comment: None,
            estimated_rows: None,
            data_length: None,
            index_length: None,
            created_at: None,
            updated_at: None,
            data_free: None,
            avg_row_length: None,
            row_format: None,
            auto_increment_next: None,
            charset: None,
        },
        |(
            engine,
            collation,
            comment,
            estimated_rows,
            data_length,
            index_length,
            data_free,
            avg_row_length,
            row_format,
            auto_increment_next,
            created_at,
            updated_at,
            charset,
        )| TableStats {
            engine,
            collation,
            comment,
            estimated_rows,
            data_length,
            index_length,
            created_at,
            updated_at,
            data_free,
            avg_row_length,
            row_format,
            auto_increment_next,
            charset,
        },
    )
}

fn preview_projections(columns: &[ColumnDescription]) -> String {
    columns
        .iter()
        .map(projection_for_column)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ColumnKind {
    Boolean,
    SignedInteger,
    UnsignedInteger,
    FloatingPoint,
    Decimal,
    Text,
    Bytes,
    Date,
    DateTime,
    Time,
    Json,
}

fn mysql_column_kind(data_type: &str) -> ColumnKind {
    let normalized = data_type.trim().to_ascii_lowercase();
    let base = normalized.split_whitespace().next().unwrap_or_default();
    let base = base.split('(').next().unwrap_or(base);
    let unsigned = normalized.split_whitespace().any(|part| part == "unsigned");

    match base {
        "bool" | "boolean" => ColumnKind::Boolean,
        "tinyint" if normalized.starts_with("tinyint(1") => ColumnKind::Boolean,
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" => {
            if unsigned {
                ColumnKind::UnsignedInteger
            } else {
                ColumnKind::SignedInteger
            }
        }
        "float" | "double" | "real" => ColumnKind::FloatingPoint,
        "decimal" | "numeric" => ColumnKind::Decimal,
        "date" => ColumnKind::Date,
        "datetime" | "timestamp" => ColumnKind::DateTime,
        "time" => ColumnKind::Time,
        "json" => ColumnKind::Json,
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => {
            ColumnKind::Bytes
        }
        "bit" => ColumnKind::UnsignedInteger,
        "geometry" | "point" | "linestring" | "polygon" | "multipoint" | "multilinestring"
        | "multipolygon" | "geometrycollection" => ColumnKind::Bytes,
        _ => ColumnKind::Text,
    }
}

fn projection_for_column(column: &ColumnDescription) -> String {
    let quoted = quote_identifier(&column.name);
    if needs_bounded_preview(column) {
        format!(
            "LEFT({quoted}, {preview_limit}) AS {quoted}",
            preview_limit = MAX_PREVIEW_CHARACTERS.saturating_add(1)
        )
    } else {
        quoted
    }
}

fn needs_bounded_preview(column: &ColumnDescription) -> bool {
    let normalized = column.data_type.trim().to_ascii_lowercase();
    let base = normalized.split_whitespace().next().unwrap_or_default();
    let base = base.split('(').next().unwrap_or(base);
    match base {
        "json" | "tinytext" | "text" | "mediumtext" | "longtext" | "tinyblob" | "blob"
        | "mediumblob" | "longblob" | "geometry" | "point" | "linestring" | "polygon"
        | "multipoint" | "multilinestring" | "multipolygon" | "geometrycollection" => true,
        "varchar" | "char" | "varbinary" | "binary" => normalized
            .split_once('(')
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .and_then(|length| length.parse::<usize>().ok())
            .map_or(true, |length| length > MAX_PREVIEW_CHARACTERS as usize),
        "enum" | "set" => false,
        _ => matches!(
            mysql_column_kind(&normalized),
            ColumnKind::Text | ColumnKind::Bytes
        ),
    }
}

/// The rendered bounded browse statement and the values bound to it. Made
/// public so Rust-only multi-sort callers can share the single source of truth
/// for SQL rendering without widening the `UniFFI` surface.
#[derive(Debug)]
pub struct PageQueryPlan<'a> {
    pub sql: String,
    pub filter_values: Vec<&'a str>,
    pub effective_sort: Option<TableSort>,
}

/// Multiplies an `EXPLAIN` row's examined-row count by its `filtered`
/// percentage. Either column may be absent or `NULL` depending on the plan;
/// that is reported as no estimate rather than as zero matching rows, because
/// the two mean different things to the caller.
fn explained_row_estimate(row: &MySqlRow) -> u64 {
    let examined: i64 = row.try_get("rows").ok().flatten().unwrap_or(0);
    let examined = u64::try_from(examined).unwrap_or(0);
    // MySQL reports `filtered` as DECIMAL, which sqlx 0.8 refuses to decode as
    // `f64` (and whose `String::compatible` also rejects DECIMAL). Its wire
    // form is an ASCII length-encoded string, so an unchecked text read plus
    // parse surfaces the optimizer's filtering instead of silently falling
    // back to 100%.
    let filtered = row
        .try_get_unchecked::<Option<String>, _>("filtered")
        .ok()
        .flatten();
    estimate_from_explained_rows(examined, filtered.as_deref())
}

fn estimate_from_explained_rows(examined: u64, filtered: Option<&str>) -> u64 {
    let retained_percent = filtered
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(100.0);
    let retained = (retained_percent / 100.0).clamp(0.0, 1.0);
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        clippy::cast_possible_truncation
    )]
    {
        (examined as f64 * retained).round() as u64
    }
}

/// Reports whether raw `IN` / `NOT IN` input parses to a bounded, non-empty
/// value list. The full parsing rules live on [`parse_in_list`].
fn valid_in_list(value: &str) -> bool {
    let items = parse_in_list(value);
    !items.is_empty() && items.len() <= MAX_IN_LIST_ITEMS
}

/// Splits raw `IN` / `NOT IN` input into bound list items without copying.
///
/// Outer parentheses are syntax, not values: `"(a, b)"`, `"a, b"`, `"(a, b"`,
/// and `"a, b)"` all parse to `["a", "b"]`. A quote only groups when it opens
/// an item, so `it's, won't` stays two items while `'a,b', c` keeps `a,b` as
/// one. Each item is trimmed and one matching pair of outer quotes is removed
/// so SQL-pasted `('a', 'b')` matches the values `a` and `b`. Bare empty items
/// from stray commas are skipped, while an explicitly quoted empty string
/// survives.
fn parse_in_list(value: &str) -> Vec<&str> {
    let mut text = value.trim();
    if text.starts_with('(') {
        text = text[1..].trim_start();
    }
    if text.ends_with(')') {
        text = text[..text.len() - 1].trim_end();
    }
    let mut items = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(stripped) = rest.strip_prefix(',') {
            rest = stripped;
            continue;
        }
        let (item, remaining) = split_in_item(rest);
        push_in_item(&mut items, item.trim());
        rest = remaining;
    }
    items
}

/// Splits one list item off the front of `rest`, returning the raw item text
/// and what follows its terminating comma (or an empty string when there is
/// no comma left). A leading quote groups until its match, so commas inside
/// stay put; a quote anywhere else is an ordinary character.
fn split_in_item(rest: &str) -> (&str, &str) {
    let bytes = rest.as_bytes();
    let first = bytes[0];
    if first != b'\'' && first != b'"' {
        return match rest.find(',') {
            Some(offset) => (&rest[..offset], &rest[offset + 1..]),
            None => (rest, ""),
        };
    }
    let mut index = 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            // Skip the escaped character without assuming it is one byte, so
            // a multi-byte sequence after a backslash never splits a slice.
            let next_len = rest[index + 1..].chars().next().map_or(1, char::len_utf8);
            index += 1 + next_len;
            continue;
        }
        if byte == first {
            if bytes.get(index + 1) == Some(&first) {
                index += 2;
                continue;
            }
            index += 1;
            break;
        }
        index += 1;
    }
    let end = index.min(rest.len());
    let remaining = rest[end..].trim_start();
    let remaining = remaining.strip_prefix(',').unwrap_or(remaining);
    (&rest[..end], remaining)
}

/// Trims one raw list segment and keeps it unless it is a bare empty from a
/// stray comma. Quote stripping happens here so emptiness is judged on the
/// bare text: `", ,"` contributes nothing, while `"''"` keeps one empty value.
fn push_in_item<'a>(items: &mut Vec<&'a str>, segment: &'a str) {
    if segment.is_empty() {
        return;
    }
    items.push(unquote_in_item(segment));
}

/// Removes one matching pair of outer quotes. Contents are kept verbatim:
/// SQL-style doubled quotes inside an item are matched literally rather than
/// unescaped, so bound values stay exact substrings of what was typed.
fn unquote_in_item(segment: &str) -> &str {
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
            return &segment[1..segment.len() - 1];
        }
    }
    segment
}

/// Builds the shared `WHERE` clause for a browse request.
///
/// The page query and the row-count query must agree exactly on validation,
/// quoting, and operator support, so both derive their predicate from here.
/// Returns an empty string when the request carries no filters.
fn build_filter_clause<'a>(
    columns: &[ColumnDescription],
    filters: &'a [TableFilter],
) -> Result<(String, Vec<&'a str>), ConnectorError> {
    let mut filter_values = Vec::with_capacity(filters.len() * 2);
    let mut conditions = Vec::with_capacity(filters.len());
    for filter in filters {
        let column = validated_column(columns, &filter.column)?;
        if !filter_operator_supports_column(filter.operator, &column.data_type) {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        let quoted = quote_identifier(&column.name);
        let condition = filter_predicate(filter, &quoted, &mut filter_values);
        conditions.push(condition);
    }
    let clause = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };
    Ok((clause, filter_values))
}

/// Builds the exact filtered count query. Deliberately carries no `ORDER BY`,
/// `LIMIT`, or `OFFSET`: the count describes the whole matching set, not the
/// displayed page.
fn build_count_query<'a>(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    filters: &'a [TableFilter],
) -> Result<(String, Vec<&'a str>), ConnectorError> {
    let (where_clause, filter_values) = build_filter_clause(columns, filters)?;
    let sql = format!(
        "SELECT COUNT(*) FROM {}.{}{where_clause}",
        quote_identifier(database),
        quote_identifier(table)
    );
    Ok((sql, filter_values))
}

/// The export query plan. `cursor_columns` is empty for a table with no
/// primary key, which is the only case that pages by row offset.
#[derive(Debug)]
struct ExportQueryPlan<'a> {
    sql: String,
    cursor_values: Vec<&'a str>,
    cursor_column_indexes: Vec<(usize, String)>,
    uses_keyset_paging: bool,
}

/// Rejects out-of-bounds export pages before any database work happens.
///
/// An export page is bounded only by row count: values are complete, so a page
/// of very large rows legitimately holds a lot of memory. `MAX_EXPORT_ROWS`
/// keeps one page bounded while staying large enough that a full-table export
/// does not become thousands of round trips.
const MAX_EXPORT_ROWS: u32 = 200;
const ALLOWED_EXPORT_ROWS: [u32; 4] = [25, 50, 100, 200];
/// An export page transfers whole rows rather than 1 KB previews, so it gets a
/// wider share of the configured budget than a grid page would.
const EXPORT_TIMEOUT_MULTIPLIER: u32 = 4;

fn validate_export_request(request: &TableExportRequest) -> Result<(), ConnectorError> {
    validate_bound("export row limit", request.page_size, MAX_EXPORT_ROWS)?;
    if !ALLOWED_EXPORT_ROWS.contains(&request.page_size) || request.offset > i64::MAX as u64 {
        return Err(ConnectorError::InvalidBrowseRequest);
    }
    if let Some(cursor) = &request.after_primary_key {
        if cursor.is_empty() || cursor.len() > MAX_PRIMARY_KEY_COLUMNS {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        for value in cursor {
            validate_identifier(&value.column, "primary key column")?;
            if value.value.len() > MAX_CELL_UPDATE_VALUE_BYTES as usize {
                return Err(ConnectorError::BoundExceeded {
                    kind: "cell identity value",
                    maximum: MAX_CELL_UPDATE_VALUE_BYTES,
                });
            }
        }
    }
    Ok(())
}

/// Projects every column at full width. Unlike the browse projection this
/// never wraps a column in `LEFT(...)`, which is the whole point: a complete
/// export must not shorten a `TEXT`, `JSON`, or `BLOB` value.
fn full_projections(columns: &[ColumnDescription]) -> String {
    columns
        .iter()
        .map(|column| quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Validates the primary-key definition the caller passed and resolves each
/// key column to its position in the projection, so the cursor can be read
/// straight out of a decoded row without a second query.
///
/// Returns an empty vector to signal offset paging when keyset paging is not
/// usable: either the table has no primary key, or at least one key column is
/// binary. A binary key cannot be compared through the text cursor binding —
/// `MySQL` compares the hex text's bytes against the column's raw bytes, so the
/// exclusive lower bound is wrong and a binary-keyed export could skip or
/// duplicate rows. Offset paging keeps every row; that is not an error, and it
/// is better than refusing to export.
fn export_cursor_columns(
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
) -> Result<Vec<(usize, String)>, ConnectorError> {
    if primary_key_columns.is_empty() {
        return Ok(Vec::new());
    }
    if primary_key_columns.len() > MAX_PRIMARY_KEY_COLUMNS {
        return Err(ConnectorError::InvalidBrowseRequest);
    }
    let mut cursor_columns = Vec::with_capacity(primary_key_columns.len());
    let mut has_binary_key = false;
    for name in primary_key_columns {
        validate_identifier(name, "primary key column")?;
        let column = validated_column(columns, name)?;
        if column.column_key != "PRI" {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        let index = columns
            .iter()
            .position(|candidate| candidate.name == column.name)
            .ok_or(ConnectorError::InvalidBrowseRequest)?;
        if mysql_column_kind(&column.data_type) == ColumnKind::Bytes {
            has_binary_key = true;
        }
        cursor_columns.push((index, column.name.clone()));
    }
    if has_binary_key {
        return Ok(Vec::new());
    }
    Ok(cursor_columns)
}

/// Builds the keyset-paged export query.
///
/// Paging is `(pk1, pk2) > (?, ?)` with the same `ORDER BY`, which `MySQL`
/// answers from the primary-key index. Because each page is a closed range of
/// the key order, a row inserted or deleted mid-export cannot shift later rows
/// into or out of an already-read page the way `OFFSET` does.
fn build_export_query<'a>(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &'a TableExportRequest,
) -> Result<ExportQueryPlan<'a>, ConnectorError> {
    validate_export_request(request)?;
    let cursor_column_indexes = export_cursor_columns(columns, primary_key_columns)?;
    let uses_keyset_paging = !cursor_column_indexes.is_empty();
    let mut sql = format!(
        "SELECT {} FROM {}.{}",
        full_projections(columns),
        quote_identifier(database),
        quote_identifier(table)
    );

    let mut cursor_values: Vec<&str> = Vec::new();
    if uses_keyset_paging {
        let key_columns = cursor_column_indexes
            .iter()
            .map(|(_, name)| quote_identifier(name))
            .collect::<Vec<_>>();
        if let Some(cursor) = &request.after_primary_key {
            // The cursor's own column order was validated when the request was
            // built; re-checking here keeps a hand-built plan from binding one
            // value against the wrong key column.
            if cursor.len() != cursor_column_indexes.len()
                || cursor
                    .iter()
                    .zip(&cursor_column_indexes)
                    .any(|(value, (_, name))| value.column != *name)
            {
                return Err(ConnectorError::InvalidBrowseRequest);
            }
            // `write!` avoids an intermediate `String` for a statement this
            // hot; the target is a `String`, which cannot fail to accept it.
            write!(
                &mut sql,
                " WHERE ({}) > ({})",
                key_columns.join(", "),
                vec!["?"; key_columns.len()].join(", ")
            )
            .expect("writing to a String cannot fail");
            cursor_values.extend(cursor.iter().map(|value| value.value.as_str()));
        }
        write!(
            &mut sql,
            " ORDER BY {}",
            key_columns
                .iter()
                .map(|column| format!("{column} ASC"))
                .collect::<Vec<_>>()
                .join(", ")
        )
        .expect("writing to a String cannot fail");
    }
    // The probe row that decides `has_more` is read but discarded, and the
    // offset binding is only consumed when offset paging is in play; the
    // placeholder is always present so one bind order serves both modes.
    sql.push_str(" LIMIT ? OFFSET ?");
    Ok(ExportQueryPlan {
        sql,
        cursor_values,
        cursor_column_indexes,
        uses_keyset_paging,
    })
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
    let (where_clause, filter_values) = build_filter_clause(columns, &request.filters)?;
    sql.push_str(&where_clause);

    let effective_sort = resolve_effective_sort(columns, request);
    if let Some(sort) = &effective_sort {
        let column = validated_column(columns, &sort.column)?;
        let direction = match sort.direction {
            SortDirection::Ascending => "ASC",
            SortDirection::Descending => "DESC",
        };
        // The SELECT list intentionally aliases each bounded text preview
        // back to its source column name. Qualify the ORDER BY expression so
        // MySQL resolves the native table column instead of that text alias.
        let qualified_column = format!(
            "{}.{}",
            quote_identifier(table),
            quote_identifier(&column.name)
        );
        write!(&mut sql, " ORDER BY {qualified_column} {direction}")
            .expect("writing to a String cannot fail");
    }
    sql.push_str(" LIMIT ? OFFSET ?");
    Ok(PageQueryPlan {
        sql,
        filter_values,
        effective_sort,
    })
}

/// Builds one qualified, validated `ORDER BY` term for a sort key.
///
/// The table qualifier is mandatory: the SELECT list aliases each bounded text
/// preview back to its source column name, and an unqualified name would let
/// `MySQL` resolve that alias instead of the native (indexed) column.
fn qualified_order_term(table: &str, column: &ColumnDescription, sort: &TableSort) -> String {
    let direction = match sort.direction {
        SortDirection::Ascending => "ASC",
        SortDirection::Descending => "DESC",
    };
    format!(
        "{}.{} {}",
        quote_identifier(table),
        quote_identifier(&column.name),
        direction
    )
}

/// Validates every sort key against live metadata and renders the ordered
/// `ORDER BY` term list. Unknown columns are rejected before any SQL is built.
fn validated_order_by(
    table: &str,
    columns: &[ColumnDescription],
    sorts: &[TableSort],
) -> Result<String, ConnectorError> {
    sorts
        .iter()
        .map(|sort| {
            let column = validated_column(columns, &sort.column)?;
            Ok(qualified_order_term(table, column, sort))
        })
        .collect::<Result<Vec<_>, ConnectorError>>()
        .map(|terms| terms.join(", "))
}

/// Rust-only multi-sort variant of [`build_page_query`].
///
/// When `extra_sorts` is empty this delegates to [`build_page_query`] so the
/// single-column path stays byte-for-byte identical. Otherwise the request's
/// resolved primary sort is extended with the validated secondary keys, all
/// qualified with `table` so an index on any key can be used.
///
/// # Errors
///
/// Returns a stable connector error for an invalid browse request, an unknown
/// sort column, or a filter value that fails validation. The empty-`extra_sorts`
/// path reports the same errors as [`build_page_query`].
pub fn build_page_query_with_sorts<'a>(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &'a TableBrowseRequest,
    projections: &str,
    extra_sorts: &[TableSort],
) -> Result<PageQueryPlan<'a>, ConnectorError> {
    if extra_sorts.is_empty() {
        return build_page_query(database, table, columns, request, projections);
    }
    validate_page_request(request)?;
    let mut sql = format!(
        "SELECT {projections} FROM {}.{}",
        quote_identifier(database),
        quote_identifier(table)
    );
    let (where_clause, filter_values) = build_filter_clause(columns, &request.filters)?;
    sql.push_str(&where_clause);

    let effective_sort = resolve_effective_sort(columns, request);
    let mut keys: Vec<TableSort> = Vec::with_capacity(extra_sorts.len().saturating_add(1));
    if let Some(primary) = &effective_sort {
        keys.push(primary.clone());
    }
    keys.extend_from_slice(extra_sorts);
    let order_by = validated_order_by(table, columns, &keys)?;
    write!(&mut sql, " ORDER BY {order_by}").expect("writing to a String cannot fail");
    sql.push_str(" LIMIT ? OFFSET ?");
    Ok(PageQueryPlan {
        sql,
        filter_values,
        effective_sort,
    })
}

/// Renders the same bounded browse query as [`render_page_sql`] but with
/// secondary sort keys inlined, for user-requested clipboard copy.
///
/// # Errors
///
/// Returns a stable connector error for an invalid browse request, an unknown
/// sort column, or a filter value that fails validation.
pub fn render_page_sql_with_sorts(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
    extra_sorts: &[TableSort],
) -> Result<String, ConnectorError> {
    let plan = build_page_query_with_sorts(
        database,
        table,
        columns,
        request,
        &preview_projections(columns),
        extra_sorts,
    )?;
    let mut literals: Vec<String> = plan
        .filter_values
        .iter()
        .map(|value| mysql_string_literal(value))
        .collect();
    literals.push(request.page_size.to_string());
    literals.push(request.offset.to_string());
    Ok(inline_query_parameters(&plan.sql, &literals))
}

/// The single-column key a keyset browse page can page by.
#[derive(Clone, Debug)]
struct KeysetBrowseKey {
    /// Position of the key column in the browse projection, used to read the
    /// next cursor straight out of a decoded row without a second query.
    projection_index: usize,
    column_name: String,
    direction: SortDirection,
}

/// Decides whether a browse request is eligible for keyset paging.
///
/// Keyset paging is restricted to the *default* key ordering so it is a pure
/// latency optimization: the first page is byte-for-byte the OFFSET page and
/// later pages continue from the same row the OFFSET page would have started
/// at. An explicit custom sort, a key-less table, a nullable or composite key,
/// a key whose value the grid would truncate, or a binary key (which cannot be
/// compared through the text cursor binding) all fall back to OFFSET.
fn keyset_browse_key(
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
) -> Option<KeysetBrowseKey> {
    if request.sort.is_some() {
        return None;
    }
    let effective_sort = resolve_effective_sort(columns, request)?;
    let column = columns
        .iter()
        .find(|candidate| candidate.name == effective_sort.column)?;
    let is_sole_primary_key = column.column_key == "PRI"
        && columns
            .iter()
            .filter(|candidate| candidate.column_key == "PRI")
            .count()
            == 1;
    if !is_sole_primary_key && column.column_key != "UNI" {
        return None;
    }
    if column.nullable
        || needs_bounded_preview(column)
        || mysql_column_kind(&column.data_type) == ColumnKind::Bytes
    {
        return None;
    }
    let projection_index = columns
        .iter()
        .position(|candidate| candidate.name == column.name)?;
    Some(KeysetBrowseKey {
        projection_index,
        column_name: column.name.clone(),
        direction: effective_sort.direction,
    })
}

/// The keyset variant of [`PageQueryPlan`]. `None` from its builder means the
/// caller must use the ordinary OFFSET plan instead.
#[derive(Debug)]
struct KeysetPagePlan<'a> {
    sql: String,
    filter_values: Vec<&'a str>,
    cursor_values: Vec<&'a str>,
    effective_sort: Option<TableSort>,
    key: KeysetBrowseKey,
}

/// Builds a keyset browse query whose first page (no cursor) has exactly the
/// same rows and order as [`build_page_query`] at offset zero. Later pages add
/// only an exclusive key predicate and keep the identical ORDER BY and LIMIT.
fn build_keyset_page_query<'a>(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &'a TableBrowseRequest,
    projections: &str,
    cursor: Option<&'a [PrimaryKeyValue]>,
) -> Result<Option<KeysetPagePlan<'a>>, ConnectorError> {
    validate_page_request(request)?;
    // A request with a non-zero offset and no cursor is an explicit page jump,
    // which a key range cannot express. Keep the existing OFFSET semantics.
    if cursor.is_none() && request.offset != 0 {
        return Ok(None);
    }
    let Some(key) = keyset_browse_key(columns, request) else {
        return Ok(None);
    };

    let mut sql = format!(
        "SELECT {projections} FROM {}.{}",
        quote_identifier(database),
        quote_identifier(table)
    );
    let (where_clause, filter_values) = build_filter_clause(columns, &request.filters)?;
    sql.push_str(&where_clause);

    let qualified_key = format!(
        "{}.{}",
        quote_identifier(table),
        quote_identifier(&key.column_name)
    );
    let mut cursor_values: Vec<&'a str> = Vec::new();
    if let Some(cursor) = cursor {
        if cursor.len() != 1 || cursor[0].column != key.column_name {
            return Err(ConnectorError::InvalidBrowseRequest);
        }
        if cursor[0].value.len() > MAX_CELL_UPDATE_VALUE_BYTES as usize {
            return Err(ConnectorError::BoundExceeded {
                kind: "cell identity value",
                maximum: MAX_CELL_UPDATE_VALUE_BYTES,
            });
        }
        let comparison = match key.direction {
            SortDirection::Ascending => ">",
            SortDirection::Descending => "<",
        };
        if where_clause.is_empty() {
            write!(&mut sql, " WHERE {qualified_key} {comparison} ?")
                .expect("writing to a String cannot fail");
        } else {
            write!(&mut sql, " AND {qualified_key} {comparison} ?")
                .expect("writing to a String cannot fail");
        }
        cursor_values.push(cursor[0].value.as_str());
    }

    let direction = match key.direction {
        SortDirection::Ascending => "ASC",
        SortDirection::Descending => "DESC",
    };
    write!(
        &mut sql,
        " ORDER BY {qualified_key} {direction} LIMIT ? OFFSET ?"
    )
    .expect("writing to a String cannot fail");
    Ok(Some(KeysetPagePlan {
        sql,
        filter_values,
        cursor_values,
        effective_sort: resolve_effective_sort(columns, request),
        key,
    }))
}

/// Renders the same bounded browse query used for a page, with its bound
/// values inlined for a user-requested clipboard copy.
///
/// # Errors
///
/// Returns the same validation error as the live page-query builder.
pub fn render_page_sql(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
) -> Result<String, ConnectorError> {
    let plan = build_page_query(
        database,
        table,
        columns,
        request,
        &preview_projections(columns),
    )?;
    let mut literals: Vec<String> = plan
        .filter_values
        .iter()
        .map(|value| mysql_string_literal(value))
        .collect();
    literals.push(request.page_size.to_string());
    literals.push(request.offset.to_string());
    Ok(inline_query_parameters(&plan.sql, &literals))
}

/// Inlines an executed filter value as a `MySQL` string literal. Quote-doubling
/// is the only escaping that is valid under both the default SQL mode and
/// `NO_BACKSLASH_ESCAPES`: backslashes stay literal, so a value containing `\`
/// or a real newline is not silently reinterpreted when server mode changes.
fn mysql_string_literal(value: &str) -> String {
    // Escape backslashes as well as quotes: under MySQL's default SQL mode a
    // trailing backslash would otherwise escape the closing quote and let a
    // filter value change the predicate that is actually executed.
    let escaped = value.replace('\\', "\\\\").replace('\'', "''");
    format!("'{escaped}'")
}

fn inline_query_parameters(sql: &str, literals: &[String]) -> String {
    let mut rendered = String::with_capacity(sql.len());
    let mut quote = None;
    let mut literal_index = 0;
    let mut characters = sql.chars().peekable();
    while let Some(character) = characters.next() {
        if let Some(current_quote) = quote {
            rendered.push(character);
            if character == '\\' {
                if let Some(escaped) = characters.next() {
                    rendered.push(escaped);
                }
            } else if character == current_quote {
                if characters.peek() == Some(&current_quote) {
                    rendered.push(characters.next().expect("peeked quote"));
                } else {
                    quote = None;
                }
            }
            continue;
        }

        match character {
            '\'' | '"' | '`' => {
                quote = Some(character);
                rendered.push(character);
            }
            '?' if literal_index < literals.len() => {
                rendered.push_str(&literals[literal_index]);
                literal_index += 1;
            }
            _ => rendered.push(character),
        }
    }
    debug_assert_eq!(literal_index, literals.len());
    rendered
}

fn filter_operator_supports_column(operator: FilterOperator, data_type: &str) -> bool {
    let kind = mysql_column_kind(data_type);
    match operator {
        FilterOperator::Contains
        | FilterOperator::DoesNotContain
        | FilterOperator::StartsWith
        | FilterOperator::DoesNotStartWith
        | FilterOperator::EndsWith
        | FilterOperator::DoesNotEndWith
        | FilterOperator::MatchesRegex
        | FilterOperator::DoesNotMatchRegex
        | FilterOperator::IsEmpty
        | FilterOperator::IsNotEmpty => {
            matches!(kind, ColumnKind::Text | ColumnKind::Json)
        }
        FilterOperator::IsTrue | FilterOperator::IsFalse => kind == ColumnKind::Boolean,
        FilterOperator::JsonContains
        | FilterOperator::JsonDoesNotContain
        | FilterOperator::HasJsonPath
        | FilterOperator::DoesNotHaveJsonPath => kind == ColumnKind::Json,
        _ => true,
    }
}

/// Builds the `IN` / `NOT IN` predicate with one bound placeholder per list
/// item, comparing the column natively so an index stays usable. An empty
/// list is unreachable through validated requests; the shared builder still
/// degrades safely for direct count-path callers instead of emitting `IN ()`.
fn in_list_predicate<'a>(
    operator: FilterOperator,
    quoted: &str,
    value: &'a str,
    filter_values: &mut Vec<&'a str>,
) -> String {
    let items = parse_in_list(value);
    if items.is_empty() {
        if operator == FilterOperator::In {
            return "1 = 0".to_owned();
        }
        return "1 = 1".to_owned();
    }
    let marks = items.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    filter_values.extend(items);
    let negation = if operator == FilterOperator::In {
        ""
    } else {
        "NOT "
    };
    format!("{quoted} {negation}IN ({marks})")
}

/// Builds one parameterized predicate. Ordered comparisons intentionally keep
/// the native column expression so `MySQL` retains its type and index semantics.
fn filter_predicate<'a>(
    filter: &'a TableFilter,
    quoted: &str,
    filter_values: &mut Vec<&'a str>,
) -> String {
    let value = filter.value.as_deref().unwrap_or_default();
    match filter.operator {
        FilterOperator::Contains | FilterOperator::DoesNotContain => {
            filter_values.push(value);
            let comparison = if filter.operator == FilterOperator::Contains {
                "> 0"
            } else {
                "= 0"
            };
            format!("LOCATE(?, {quoted}) {comparison}")
        }
        FilterOperator::StartsWith | FilterOperator::DoesNotStartWith => {
            filter_values.extend([value, value]);
            let comparison = if filter.operator == FilterOperator::StartsWith {
                "="
            } else {
                "<>"
            };
            format!("LEFT({quoted}, CHAR_LENGTH(?)) {comparison} ?")
        }
        FilterOperator::EndsWith | FilterOperator::DoesNotEndWith => {
            filter_values.extend([value, value]);
            let comparison = if filter.operator == FilterOperator::EndsWith {
                "="
            } else {
                "<>"
            };
            format!("RIGHT({quoted}, CHAR_LENGTH(?)) {comparison} ?")
        }
        FilterOperator::MatchesRegex | FilterOperator::DoesNotMatchRegex => {
            filter_values.push(value);
            let prefix = if filter.operator == FilterOperator::MatchesRegex {
                ""
            } else {
                "NOT "
            };
            format!("{prefix}REGEXP_LIKE({quoted}, ?)")
        }
        FilterOperator::Equal
        | FilterOperator::NotEqual
        | FilterOperator::GreaterThan
        | FilterOperator::GreaterOrEqual
        | FilterOperator::LessThan
        | FilterOperator::LessOrEqual => {
            filter_values.push(value);
            let comparison = match filter.operator {
                FilterOperator::Equal => "=",
                FilterOperator::NotEqual => "<>",
                FilterOperator::GreaterThan => ">",
                FilterOperator::GreaterOrEqual => ">=",
                FilterOperator::LessThan => "<",
                FilterOperator::LessOrEqual => "<=",
                _ => unreachable!("grouped ordered filter operator"),
            };
            format!("{quoted} {comparison} ?")
        }
        FilterOperator::Between | FilterOperator::NotBetween => {
            filter_values.extend([value, filter.second_value.as_deref().unwrap_or_default()]);
            let negation = if filter.operator == FilterOperator::Between {
                ""
            } else {
                "NOT "
            };
            format!("{quoted} {negation}BETWEEN ? AND ?")
        }
        FilterOperator::In | FilterOperator::NotIn => {
            in_list_predicate(filter.operator, quoted, value, filter_values)
        }
        FilterOperator::IsEmpty => format!("CAST({quoted} AS CHAR) = ''"),
        FilterOperator::IsNotEmpty => format!("CAST({quoted} AS CHAR) <> ''"),
        FilterOperator::IsTrue => format!("{quoted} IS TRUE"),
        FilterOperator::IsFalse => format!("{quoted} IS FALSE"),
        FilterOperator::JsonContains | FilterOperator::JsonDoesNotContain => {
            filter_values.push(value);
            let prefix = if filter.operator == FilterOperator::JsonContains {
                ""
            } else {
                "NOT "
            };
            format!("{prefix}JSON_CONTAINS({quoted}, CAST(? AS JSON))")
        }
        FilterOperator::HasJsonPath | FilterOperator::DoesNotHaveJsonPath => {
            filter_values.push(value);
            let prefix = if filter.operator == FilterOperator::HasJsonPath {
                ""
            } else {
                "NOT "
            };
            format!("{prefix}JSON_CONTAINS_PATH({quoted}, 'one', ?)")
        }
        FilterOperator::IsNull => format!("{quoted} IS NULL"),
        FilterOperator::IsNotNull => format!("{quoted} IS NOT NULL"),
    }
}

/// Parses each column's type name once per page. Callers must reuse the
/// result for every row: parsing per cell repeats identical string work for
/// each of the page's thousands of cells.
fn column_kinds(columns: &[ColumnDescription]) -> Vec<ColumnKind> {
    columns
        .iter()
        .map(|column| mysql_column_kind(&column.data_type))
        .collect()
}

/// Decodes one raw row against pre-parsed column kinds.
fn decode_row(row: &MySqlRow, kinds: &[ColumnKind]) -> Result<Vec<TableCellValue>, ConnectorError> {
    let mut cells = Vec::with_capacity(kinds.len());
    for (index, kind) in kinds.iter().enumerate() {
        cells.push(decode_cell(row, index, *kind)?);
    }
    Ok(cells)
}

/// Export variant of [`decode_row`]. Identical typing, but the bounded preview
/// step is skipped so a complete-table export carries whole values. The server
/// side is unbounded too: the export projection never wraps a column in
/// `LEFT(...)`, so this decoder is what keeps the grid's 1 KB preview cap from
/// leaking into exported files.
fn decode_full_row(
    row: &MySqlRow,
    kinds: &[ColumnKind],
) -> Result<Vec<TableCellValue>, ConnectorError> {
    let mut cells = Vec::with_capacity(kinds.len());
    for (index, kind) in kinds.iter().enumerate() {
        cells.push(decode_complete_cell(row, index, *kind)?);
    }
    Ok(cells)
}

fn decode_complete_cell(
    row: &MySqlRow,
    index: usize,
    kind: ColumnKind,
) -> Result<TableCellValue, ConnectorError> {
    match kind {
        ColumnKind::Boolean => decode_optional(row.try_get(index), TableCellValue::Boolean),
        ColumnKind::SignedInteger => {
            decode_optional(row.try_get(index), TableCellValue::SignedInteger)
        }
        ColumnKind::UnsignedInteger => {
            decode_optional(row.try_get(index), TableCellValue::UnsignedInteger)
        }
        ColumnKind::FloatingPoint => {
            decode_optional(row.try_get(index), TableCellValue::FloatingPoint)
        }
        ColumnKind::Decimal => decode_optional_unchecked(row, index, TableCellValue::Decimal),
        ColumnKind::Text => {
            decode_optional(row.try_get(index), |value: String| TableCellValue::Text {
                value,
                truncated: false,
            })
        }
        ColumnKind::Bytes => {
            decode_optional(row.try_get(index), |value: Vec<u8>| TableCellValue::Bytes {
                value,
                truncated: false,
            })
        }
        ColumnKind::Date => decode_temporal_bytes(row, index, TemporalKind::Date),
        ColumnKind::DateTime => decode_temporal_bytes(row, index, TemporalKind::DateTime),
        ColumnKind::Time => decode_optional(
            row.try_get::<Option<sqlx::mysql::types::MySqlTime>, _>(index),
            |value| TableCellValue::Time(value.to_string()),
        ),
        ColumnKind::Json => decode_complete_json(row, index),
    }
}

fn decode_complete_json(row: &MySqlRow, index: usize) -> Result<TableCellValue, ConnectorError> {
    let value = row
        .try_get_unchecked::<Option<Vec<u8>>, _>(index)
        .map_err(|_| ConnectorError::CellDecode)?;
    let Some(value) = value else {
        return Ok(TableCellValue::Null);
    };
    let value = String::from_utf8(value).map_err(|_| ConnectorError::CellDecode)?;
    Ok(TableCellValue::Json {
        value,
        truncated: false,
    })
}

/// Ad-hoc query variant of [`decode_row`] for one streamed row, tolerating
/// unfaithful prepared-statement metadata through a per-cell fallback chain.
/// Kinds must be parsed once per page by the caller, not once per cell.
fn decode_query_row_with_limit(
    row: &MySqlRow,
    kinds: &[ColumnKind],
    limit: u32,
) -> Result<Vec<TableCellValue>, ConnectorError> {
    let mut cells = Vec::with_capacity(kinds.len());
    for (index, kind) in kinds.iter().enumerate() {
        cells.push(decode_query_cell(row, index, *kind, limit)?);
    }
    Ok(cells)
}

fn decode_cell(
    row: &MySqlRow,
    index: usize,
    kind: ColumnKind,
) -> Result<TableCellValue, ConnectorError> {
    decode_cell_with_limit(row, index, kind, MAX_PREVIEW_CHARACTERS)
}

fn decode_cell_with_limit(
    row: &MySqlRow,
    index: usize,
    kind: ColumnKind,
    limit: u32,
) -> Result<TableCellValue, ConnectorError> {
    match kind {
        ColumnKind::Boolean => decode_optional(row.try_get(index), TableCellValue::Boolean),
        ColumnKind::SignedInteger => {
            decode_optional(row.try_get(index), TableCellValue::SignedInteger)
        }
        ColumnKind::UnsignedInteger => {
            decode_optional(row.try_get(index), TableCellValue::UnsignedInteger)
        }
        ColumnKind::FloatingPoint => {
            decode_optional(row.try_get(index), TableCellValue::FloatingPoint)
        }
        ColumnKind::Decimal => decode_optional_unchecked(row, index, TableCellValue::Decimal),
        ColumnKind::Text => decode_optional(row.try_get(index), |value: String| {
            let (value, truncated) = bounded_text_preview_with_limit(value, limit);
            TableCellValue::Text { value, truncated }
        }),
        ColumnKind::Bytes => decode_optional(row.try_get(index), |value: Vec<u8>| {
            let (value, truncated) = bounded_bytes_preview_with_limit(value, limit);
            TableCellValue::Bytes { value, truncated }
        }),
        ColumnKind::Date => decode_temporal_bytes(row, index, TemporalKind::Date),
        ColumnKind::DateTime => decode_temporal_bytes(row, index, TemporalKind::DateTime),
        ColumnKind::Time => decode_optional(
            row.try_get::<Option<sqlx::mysql::types::MySqlTime>, _>(index),
            |value| TableCellValue::Time(value.to_string()),
        ),
        // SQLx 0.8 reports a native MySQL JSON result as `JSON`, while its
        // ordinary String decoder intentionally accepts only text types. The
        // MySQL wire payload is still UTF-8 JSON text, so bypass only that
        // compatibility check and decode the bytes without changing the SQL
        // expression or asking the server to cast the preview.
        ColumnKind::Json => decode_json_preview_with_limit(row, index, limit),
    }
}

fn decode_json_preview_with_limit(
    row: &MySqlRow,
    index: usize,
    limit: u32,
) -> Result<TableCellValue, ConnectorError> {
    let value = row
        .try_get_unchecked::<Option<Vec<u8>>, _>(index)
        .map_err(|_| ConnectorError::CellDecode)?;
    let Some(value) = value else {
        return Ok(TableCellValue::Null);
    };
    let value = String::from_utf8(value).map_err(|_| ConnectorError::CellDecode)?;
    let (value, truncated) = bounded_text_preview_with_limit(value, limit);
    Ok(TableCellValue::Json { value, truncated })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TemporalKind {
    Date,
    DateTime,
}

/// Decodes `MySQL`'s binary-protocol date/datetime payload without adding a
/// heavyweight date crate to the connector. The query uses prepared
/// statements, so temporal values arrive as a length-prefixed binary value;
/// the UTF-8 branch keeps the helper safe if a text-protocol row is ever used
/// by a connector test or future adapter.
fn decode_temporal_bytes(
    row: &MySqlRow,
    index: usize,
    kind: TemporalKind,
) -> Result<TableCellValue, ConnectorError> {
    let value = row
        .try_get_unchecked::<Option<&[u8]>, _>(index)
        .map_err(|_| ConnectorError::CellDecode)?;
    let value = if let Some(value) = value {
        value
    } else {
        // sqlx 0.8.6's `is_null` treats a binary temporal value whose first
        // byte is `\0` (MySQL's zero-date wire form) as SQL NULL, so the
        // `Option` decoder hides it. The unchecked byte decoder skips
        // `is_null`; a genuine NULL surfaces as `Err` and stays Null.
        let Ok(raw) = row.try_get_unchecked::<&[u8], _>(index) else {
            return Ok(TableCellValue::Null);
        };
        if raw.first() != Some(&0) {
            return Ok(TableCellValue::Null);
        }
        raw
    };
    let rendered = match kind {
        TemporalKind::Date => decode_mysql_date(value),
        TemporalKind::DateTime => decode_mysql_datetime(value),
    }
    .ok_or(ConnectorError::CellDecode)?;
    Ok(match kind {
        TemporalKind::Date => TableCellValue::Date(rendered),
        TemporalKind::DateTime => TableCellValue::DateTime(rendered),
    })
}

fn is_mysql_text_date(value: &[u8]) -> bool {
    value.len() == 10
        && (value.iter().all(u8::is_ascii_digit)
            || (value[4] == b'-'
                && value[7] == b'-'
                && value
                    .iter()
                    .enumerate()
                    .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())))
}

fn decode_mysql_date(value: &[u8]) -> Option<String> {
    // MySQL wires a zero-date as a single zero length byte; render its
    // canonical text instead of failing the page (F-031).
    if value.first() == Some(&0) {
        return Some("0000-00-00".to_owned());
    }
    // The text protocol sends DATE as `YYYY-MM-DD`. Detect that shape before
    // the binary path so its ASCII bytes are never read as little-endian ints.
    if is_mysql_text_date(value) {
        return std::str::from_utf8(value).ok().map(str::to_owned);
    }
    let payload = value
        .first()
        .and_then(|length| (usize::from(*length) + 1 == value.len()).then_some(&value[1..]))
        .unwrap_or(value);
    if payload.len() < 4 {
        return None;
    }
    let year = u16::from_le_bytes([payload[0], payload[1]]);
    let month = payload[2];
    let day = payload[3];
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn decode_mysql_datetime(value: &[u8]) -> Option<String> {
    // MySQL wires a zero-date as a single zero length byte; render its
    // canonical text instead of failing the page (F-031).
    if value.first() == Some(&0) {
        return Some("0000-00-00 00:00:00".to_owned());
    }
    if value.len() >= 19 && value[4] == b'-' {
        return std::str::from_utf8(value).ok().map(str::to_owned);
    }
    let (length, payload) = value
        .first()
        .and_then(|length| {
            (usize::from(*length) + 1 == value.len()).then_some((*length, &value[1..]))
        })
        .unwrap_or((u8::try_from(value.len()).unwrap_or(u8::MAX), value));
    if payload.len() < 4 || length < 4 {
        return None;
    }
    let year = u16::from_le_bytes([payload[0], payload[1]]);
    let month = payload[2];
    let day = payload[3];
    if length == 4 {
        return Some(format!("{year:04}-{month:02}-{day:02} 00:00:00"));
    }
    if payload.len() < 7 {
        return None;
    }
    let hour = payload[4];
    let minute = payload[5];
    let second = payload[6];
    let mut rendered = format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}");
    // MySQL's binary DATETIME adds 1 byte of fraction for fsp 1-2 (length 8),
    // 2 bytes for fsp 3-4 (length 9) and 4 bytes for fsp 5-6 (length 11). sqlx
    // reads the tail as one little-endian microsecond value, so do the same.
    let fraction_len = if matches!(length, 8 | 9 | 11) {
        usize::from(length) - 7
    } else {
        0
    };
    if fraction_len > 0 {
        let tail = payload.get(7..7 + fraction_len)?;
        let micros = tail.iter().enumerate().fold(0u32, |value, (index, byte)| {
            value | (u32::from(*byte) << (8 * index))
        });
        if micros > 0 {
            write!(&mut rendered, ".{micros:06}").expect("writing to a String cannot fail");
        }
    }
    Some(rendered)
}

fn decode_optional<T, F>(
    result: Result<Option<T>, sqlx::Error>,
    map: F,
) -> Result<TableCellValue, ConnectorError>
where
    F: FnOnce(T) -> TableCellValue,
{
    result
        .map(|value| value.map_or(TableCellValue::Null, map))
        .map_err(|_| ConnectorError::CellDecode)
}

fn decode_optional_unchecked<F>(
    row: &MySqlRow,
    index: usize,
    map: F,
) -> Result<TableCellValue, ConnectorError>
where
    F: FnOnce(String) -> TableCellValue,
{
    row.try_get_unchecked::<Option<String>, _>(index)
        .map(|value| value.map_or(TableCellValue::Null, map))
        .map_err(|_| ConnectorError::CellDecode)
}

#[cfg(test)]
fn bounded_text_preview(value: String) -> (String, bool) {
    bounded_text_preview_with_limit(value, MAX_PREVIEW_CHARACTERS)
}

fn bounded_text_preview_with_limit(value: String, limit: u32) -> (String, bool) {
    // A byte length within the preview bound guarantees the character count
    // is too: every character occupies at least one byte. Only longer byte
    // payloads pay for the character walk. This also covers values already
    // bounded server-side by `LEFT(col, 1025)`: short cells skip re-truncation
    // while the at-most-one-char-overlong remainder still sets the flag.
    if value.len() <= limit as usize {
        return (value, false);
    }
    let mut character_indices = value.char_indices();
    if let Some((truncate_at, _)) = character_indices.nth(limit as usize) {
        let mut value = value;
        value.truncate(truncate_at);
        (value, true)
    } else {
        (value, false)
    }
}

#[cfg(test)]
fn bounded_bytes_preview(value: Vec<u8>) -> (Vec<u8>, bool) {
    bounded_bytes_preview_with_limit(value, MAX_PREVIEW_CHARACTERS)
}

fn bounded_bytes_preview_with_limit(mut value: Vec<u8>, limit: u32) -> (Vec<u8>, bool) {
    if value.len() > limit as usize {
        value.truncate(limit as usize);
        (value, true)
    } else {
        (value, false)
    }
}

/// Decodes one ad-hoc query result cell tolerantly.
///
/// Prepared-statement metadata is not always truthful: proxies and tunnels
/// can report text columns as VARBINARY, and native `JSON` values are never
/// `String`-compatible in `SQLx`'s binary protocol. Ad-hoc SQL cannot be
/// rewritten per column the way browse projections are, so after the typed
/// attempt fails this retries through an ordered fallback chain and only
/// fails when nothing decodes.
fn decode_query_cell(
    row: &MySqlRow,
    index: usize,
    kind: ColumnKind,
    limit: u32,
) -> Result<TableCellValue, ConnectorError> {
    match decode_cell_with_limit(row, index, kind, limit) {
        Ok(value) => Ok(value),
        Err(_) => fallback_decode_query_cell(row, index, limit),
    }
}

fn fallback_decode_query_cell(
    row: &MySqlRow,
    index: usize,
    limit: u32,
) -> Result<TableCellValue, ConnectorError> {
    if let Ok(value) = row.try_get::<Option<String>, _>(index) {
        return Ok(value.map_or(TableCellValue::Null, |text| {
            cell_value_from_text_with_limit(text, limit)
        }));
    }
    if let Ok(value) = row.try_get::<Option<Vec<u8>>, _>(index) {
        return Ok(value.map_or(TableCellValue::Null, |bytes| {
            cell_value_from_bytes_with_limit(bytes, limit)
        }));
    }
    tracing::warn!(
        event = "query_cell_decode_fallback_failed",
        column_index = index
    );
    Err(ConnectorError::CellDecode)
}

/// Prefers human-readable text whenever the bytes are valid UTF-8, falling
/// back to a bounded byte preview for genuinely binary values.
#[cfg(test)]
fn cell_value_from_bytes(bytes: Vec<u8>) -> TableCellValue {
    cell_value_from_bytes_with_limit(bytes, MAX_PREVIEW_CHARACTERS)
}

fn cell_value_from_bytes_with_limit(bytes: Vec<u8>, limit: u32) -> TableCellValue {
    match String::from_utf8(bytes) {
        Ok(text) => cell_value_from_text_with_limit(text, limit),
        Err(error) => {
            let (value, truncated) = bounded_bytes_preview_with_limit(error.into_bytes(), limit);
            TableCellValue::Bytes { value, truncated }
        }
    }
}

#[cfg(test)]
fn cell_value_from_text(value: String) -> TableCellValue {
    cell_value_from_text_with_limit(value, MAX_PREVIEW_CHARACTERS)
}

fn cell_value_from_text_with_limit(value: String, limit: u32) -> TableCellValue {
    let (value, truncated) = bounded_text_preview_with_limit(value, limit);
    TableCellValue::Text { value, truncated }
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

#[derive(Debug)]
struct CellUpdateQueryPlan {
    sql: String,
}

fn validate_cell_update_request(request: &CellUpdateRequest) -> Result<(), ConnectorError> {
    validate_identifier(&request.target_column, "column")?;
    validate_cell_primary_key_values(&request.primary_key_values)?;
    if request
        .new_value
        .as_ref()
        .is_some_and(|value| value.len() > MAX_CELL_UPDATE_VALUE_BYTES as usize)
    {
        return Err(ConnectorError::BoundExceeded {
            kind: "cell update value",
            maximum: MAX_CELL_UPDATE_VALUE_BYTES,
        });
    }
    Ok(())
}

fn validate_cell_read_request(request: &CellReadRequest) -> Result<(), ConnectorError> {
    validate_identifier(&request.target_column, "column")?;
    validate_cell_primary_key_values(&request.primary_key_values)
}

fn validate_row_delete_request(request: &RowDeleteRequest) -> Result<(), ConnectorError> {
    if request.rows.is_empty() || request.rows.len() > MAX_ROW_DELETE_COUNT {
        return Err(ConnectorError::InvalidRowDelete);
    }
    for row in &request.rows {
        validate_cell_primary_key_values(row).map_err(|error| match error {
            ConnectorError::BoundExceeded { kind, maximum } => {
                ConnectorError::BoundExceeded { kind, maximum }
            }
            _ => ConnectorError::InvalidRowDelete,
        })?;
    }
    Ok(())
}

/// Policy gate shared by both update-cell entry points; read-only profiles
/// are rejected before any validation or database work happens.
fn guard_cell_update(
    access_mode: AccessMode,
    database: &str,
    table: &str,
    request: &CellUpdateRequest,
) -> Result<(), ConnectorError> {
    if access_mode == AccessMode::ReadOnly {
        return Err(ConnectorError::ReadOnly);
    }
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_cell_update_request(request)
}

fn guard_cell_read(
    database: &str,
    table: &str,
    request: &CellReadRequest,
) -> Result<(), ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_cell_read_request(request)
}

/// Policy gate shared by both delete-rows entry points; read-only profiles
/// are rejected before any validation or database work happens.
fn guard_row_delete(
    access_mode: AccessMode,
    database: &str,
    table: &str,
    request: &RowDeleteRequest,
) -> Result<(), ConnectorError> {
    if access_mode == AccessMode::ReadOnly {
        return Err(ConnectorError::ReadOnly);
    }
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_row_delete_request(request)
}

fn validate_cell_primary_key_values(
    primary_key_values: &[my_dbms_domain::PrimaryKeyValue],
) -> Result<(), ConnectorError> {
    if primary_key_values.is_empty() || primary_key_values.len() > MAX_PRIMARY_KEY_COLUMNS {
        return Err(ConnectorError::InvalidCellUpdate);
    }
    for primary_key in primary_key_values {
        validate_identifier(&primary_key.column, "primary key column")?;
        if primary_key.value.len() > MAX_CELL_UPDATE_VALUE_BYTES as usize {
            return Err(ConnectorError::BoundExceeded {
                kind: "cell identity value",
                maximum: MAX_CELL_UPDATE_VALUE_BYTES,
            });
        }
    }
    Ok(())
}

fn cell_primary_key_predicates(
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    supplied: &[my_dbms_domain::PrimaryKeyValue],
) -> Result<String, ConnectorError> {
    let actual_primary_keys = primary_key_columns
        .iter()
        .map(|name| {
            validate_identifier(name, "primary key column")?;
            let column = validated_column(columns, name)?;
            if column.column_key != "PRI" {
                return Err(ConnectorError::InvalidCellUpdate);
            }
            Ok(column.name.as_str())
        })
        .collect::<Result<Vec<_>, ConnectorError>>()?;
    if actual_primary_keys.is_empty()
        || actual_primary_keys.len() != supplied.len()
        || actual_primary_keys
            .iter()
            .zip(supplied)
            .any(|(expected, supplied)| *expected != supplied.column)
    {
        return Err(ConnectorError::InvalidCellUpdate);
    }

    Ok(actual_primary_keys
        .iter()
        .map(|column| format!("{} = ?", quote_identifier(column)))
        .collect::<Vec<_>>()
        .join(" AND "))
}

fn build_cell_update_query(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellUpdateRequest,
) -> Result<CellUpdateQueryPlan, ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_cell_update_request(request)?;
    let target = validated_column(columns, &request.target_column)?;
    let predicates =
        cell_primary_key_predicates(columns, primary_key_columns, &request.primary_key_values)?;
    Ok(CellUpdateQueryPlan {
        sql: format!(
            "UPDATE {}.{} SET {} = ? WHERE {}",
            quote_identifier(database),
            quote_identifier(table),
            quote_identifier(&target.name),
            predicates
        ),
    })
}

/// Same bounded projection as an ordinary complete-cell read, plus a row lock
/// held until the guarded write's transaction ends.
fn build_cell_read_for_update_query(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellReadRequest,
) -> Result<CellUpdateQueryPlan, ConnectorError> {
    let read = build_cell_read_query(database, table, columns, primary_key_columns, request)?;
    Ok(CellUpdateQueryPlan {
        sql: format!("{} FOR UPDATE", read.sql),
    })
}

fn build_cell_read_query(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellReadRequest,
) -> Result<CellUpdateQueryPlan, ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_cell_read_request(request)?;
    let target = validated_column(columns, &request.target_column)?;
    let predicates =
        cell_primary_key_predicates(columns, primary_key_columns, &request.primary_key_values)?;
    let quoted = quote_identifier(&target.name);
    // A binary cell rendered through `CAST(... AS CHAR)` loses bytes that are
    // not valid UTF-8, so it can never match the grid's `0x<hex>` value and its
    // OCTET_LENGTH measures the cast text. Read raw bytes via HEX instead;
    // every other column kind keeps the byte-identical original statement.
    let sql = if mysql_column_kind(&target.data_type) == ColumnKind::Bytes {
        format!(
            "SELECT IF(COALESCE(OCTET_LENGTH({0}), 0) > {max}, NULL, HEX({0})), COALESCE(OCTET_LENGTH({0}), 0) FROM {database}.{table} WHERE {predicates} LIMIT 1",
            quoted,
            max = MAX_CELL_UPDATE_VALUE_BYTES,
            database = quote_identifier(database),
            table = quote_identifier(table),
            predicates = predicates
        )
    } else {
        format!(
            "SELECT IF(COALESCE(OCTET_LENGTH(CAST({0} AS CHAR)), 0) > {max}, NULL, CAST({0} AS CHAR)), COALESCE(OCTET_LENGTH(CAST({0} AS CHAR)), 0) FROM {database}.{table} WHERE {predicates} LIMIT 1",
            quoted,
            max = MAX_CELL_UPDATE_VALUE_BYTES,
            database = quote_identifier(database),
            table = quote_identifier(table),
            predicates = predicates
        )
    };
    Ok(CellUpdateQueryPlan { sql })
}

/// Decodes the grid's `0x<lowercase hex>` binary cell text (and `MySQL`'s
/// prefix-less uppercase `HEX()` output) into exact bytes. Invalid text is
/// rejected rather than treated as a match.
fn decode_hex_cell(value: Option<&str>) -> Option<Vec<u8>> {
    let value = value?;
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    if digits.len() % 2 != 0 {
        return None;
    }
    let bytes = digits.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        decoded.push(u8::try_from((high << 4) | low).ok()?);
    }
    Some(decoded)
}

fn hex_cell_literal(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().saturating_mul(2).saturating_add(2));
    text.push_str("0x");
    for byte in bytes {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn guarded_value_unchanged(
    bytes_target: bool,
    server: Option<&str>,
    loaded_value: Option<&str>,
) -> bool {
    if bytes_target {
        match loaded_value {
            Some(loaded) if decode_hex_cell(Some(loaded)).is_none() => false,
            _ => decode_hex_cell(server) == decode_hex_cell(loaded_value),
        }
    } else {
        server == loaded_value
    }
}

fn guarded_conflict_server(bytes_target: bool, server: Option<&str>) -> Option<String> {
    if bytes_target {
        decode_hex_cell(server).map(|bytes| hex_cell_literal(&bytes))
    } else {
        server.map(str::to_owned)
    }
}

/// One `DELETE` per row so each statement can be held to exactly one
/// affected row inside the surrounding transaction.
fn build_row_delete_statements(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &RowDeleteRequest,
) -> Result<Vec<CellUpdateQueryPlan>, ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    validate_row_delete_request(request)?;
    request
        .rows
        .iter()
        .map(|row| {
            let predicates = cell_primary_key_predicates(columns, primary_key_columns, row)?;
            Ok(CellUpdateQueryPlan {
                sql: format!(
                    "DELETE FROM {}.{} WHERE {}",
                    quote_identifier(database),
                    quote_identifier(table),
                    predicates
                ),
            })
        })
        .collect()
}

fn require_single_row_affected(actual: u64) -> Result<(), ConnectorError> {
    if actual == 1 {
        Ok(())
    } else {
        Err(ConnectorError::RowCountMismatch {
            expected: 1,
            actual,
        })
    }
}

/// Renders the exact executed statement for user confirmation. Built from the
/// same plan and bind order the executor uses so the preview cannot drift.
///
/// # Errors
/// Returns the same validation errors the executor would for this request.
pub fn preview_cell_update_sql(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellUpdateRequest,
) -> Result<String, ConnectorError> {
    validate_cell_update_request(request)?;
    let plan = build_cell_update_query(database, table, columns, primary_key_columns, request)?;
    let mut params = vec![request.new_value.as_deref()];
    params.extend(
        request
            .primary_key_values
            .iter()
            .map(|key| Some(key.value.as_str())),
    );
    render_statement_preview(&plan.sql, &params).ok_or(ConnectorError::InvalidCellUpdate)
}

/// Renders one previewed `DELETE` per row, in execution order.
///
/// # Errors
/// Returns the same validation errors the executor would for this request.
pub fn preview_row_delete_sql(
    database: &str,
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &RowDeleteRequest,
) -> Result<Vec<String>, ConnectorError> {
    build_row_delete_statements(database, table, columns, primary_key_columns, request)?
        .iter()
        .zip(&request.rows)
        .map(|(plan, row)| {
            let params: Vec<Option<&str>> =
                row.iter().map(|key| Some(key.value.as_str())).collect();
            render_statement_preview(&plan.sql, &params).ok_or(ConnectorError::InvalidRowDelete)
        })
        .collect()
}

/// Substitutes `?` placeholders outside backtick-quoted identifiers. Returns
/// `None` when the placeholder and parameter counts disagree.
fn render_statement_preview(sql: &str, params: &[Option<&str>]) -> Option<String> {
    let mut rendered = String::with_capacity(sql.len());
    let mut remaining = params.iter();
    let mut in_identifier = false;
    for character in sql.chars() {
        match character {
            '`' => {
                in_identifier = !in_identifier;
                rendered.push(character);
            }
            '?' if !in_identifier => rendered.push_str(&sql_literal(*remaining.next()?)),
            _ => rendered.push(character),
        }
    }
    remaining.next().is_none().then_some(rendered)
}

/// Values containing control characters are rendered as hex literals so the
/// preview shows the exact bytes rather than invisible characters.
fn sql_literal(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "NULL".to_owned();
    };
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        let mut literal = String::from("X'");
        for byte in value.bytes() {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            literal.push(char::from(HEX[usize::from(byte >> 4)]));
            literal.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
        literal.push('\'');
        return literal;
    }
    let mut literal = String::with_capacity(value.len() + 2);
    literal.push('\'');
    for c in value.chars() {
        match c {
            '\'' => literal.push_str("''"),
            '\\' => literal.push_str("\\\\"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '\t' => literal.push_str("\\t"),
            _ => literal.push(c),
        }
    }
    literal.push('\'');
    literal
}

fn validate_identifier(value: &str, kind: &'static str) -> Result<(), ConnectorError> {
    if value.is_empty() || value.len() > 64 || value.contains('\0') {
        return Err(ConnectorError::InvalidIdentifier { kind });
    }
    Ok(())
}

fn build_create_table_sql_query(database: &str, table: &str) -> Result<String, ConnectorError> {
    validate_identifier(database, "database")?;
    validate_identifier(table, "table")?;
    Ok(format!(
        "SHOW CREATE TABLE {}.{}",
        quote_identifier(database),
        quote_identifier(table)
    ))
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
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::Duration,
    };

    use my_dbms_domain::{
        AccessMode, CellReadRequest, CellUpdateRequest, ConnectionConfig, FilterOperator,
        PrimaryKeyValue, RowDeleteRequest, SortDirection, TableBrowseRequest, TableExportRequest,
        TableFilter, TableSort, TlsMode,
    };

    use super::TableCellValue;
    use super::{
        bounded_bytes_preview, bounded_text_preview, build_cell_read_for_update_query,
        build_cell_read_query, build_cell_update_query, build_create_table_sql_query,
        build_export_query, build_keyset_page_query, build_page_query, build_row_delete_statements,
        cell_cursor_text, decode_hex_cell, foreign_key_target, full_projections, group_index_rows,
        guard_row_delete, guarded_conflict_server, guarded_value_unchanged, hex_cell_literal,
        keyset_browse_key, liveness_probe, map_sqlx_error_with_pool_state, mysql_column_kind,
        ping_succeeded, preview_cell_update_sql, preview_projections, preview_row_delete_sql,
        projection_for_column, quote_identifier, render_page_sql, render_statement_preview,
        require_single_row_affected, should_liveness_ping, single_column_foreign_keys, sql_literal,
        validate_bound, validate_cell_read_request, validate_cell_update_request,
        validate_export_request, validate_page_request, validate_query_request,
        validate_query_statement, validate_row_delete_request, validate_visible_columns,
        ColumnDescription, ConnectorError, CountTimeout, DatabaseExplorer, MySqlExplorer,
        PoolStateAtFailure, ALLOWED_EXPORT_ROWS, ALLOWED_PAGE_ROWS,
        CONTAINS_QUERY_TIMEOUT_MULTIPLIER, COUNT_QUERY_TIMEOUT, EXACT_COUNT_ROW_LIMIT,
        LIVENESS_PING_IDLE_THRESHOLD, MAX_EXPORT_ROWS, MAX_PAGE_ROWS, MAX_QUERY_ROWS,
        MAX_ROW_DELETE_COUNT,
    };

    fn query_request(sql: &str) -> my_dbms_domain::QueryRequest {
        my_dbms_domain::QueryRequest {
            sql: sql.to_owned(),
            row_limit: 25,
        }
    }

    #[test]
    fn foreign_key_extraction_keeps_only_unambiguous_single_column_keys() {
        let keys = single_column_foreign_keys(vec![
            (
                "fk_customer".into(),
                "customer_id".into(),
                "customers".into(),
                "id".into(),
            ),
            (
                "fk_composite".into(),
                "tenant_id".into(),
                "tenants".into(),
                "id".into(),
            ),
            (
                "fk_composite".into(),
                "tenant_seq".into(),
                "tenants".into(),
                "seq".into(),
            ),
            (
                "fk_status_primary".into(),
                "status_id".into(),
                "statuses".into(),
                "id".into(),
            ),
            (
                "fk_status_archive".into(),
                "status_id".into(),
                "archived_statuses".into(),
                "id".into(),
            ),
        ]);
        assert_eq!(
            keys.len(),
            1,
            "composite and duplicated columns are dropped"
        );
        assert_eq!(keys[0].column, "customer_id");
        assert_eq!(keys[0].referenced_table, "customers");
        assert_eq!(keys[0].referenced_column, "id");
        assert!(single_column_foreign_keys(Vec::new()).is_empty());
    }

    #[test]
    fn foreign_key_extraction_is_ordered_and_self_references_are_allowed() {
        let keys = single_column_foreign_keys(vec![
            (
                "fk_parent".into(),
                "parent_id".into(),
                "nodes".into(),
                "id".into(),
            ),
            (
                "fk_owner".into(),
                "owner_id".into(),
                "users".into(),
                "id".into(),
            ),
        ]);
        assert_eq!(keys[0].column, "owner_id");
        assert_eq!(keys[1].column, "parent_id");
        assert_eq!(keys[1].referenced_table, "nodes");
    }

    #[test]
    fn foreign_key_query_excludes_cross_schema_targets() {
        let sql = super::FOREIGN_KEY_SQL;
        assert!(sql.contains("referenced_table_schema = ?"));
        assert_eq!(sql.matches('?').count(), 3);
    }

    #[test]
    fn foreign_key_target_requires_one_matching_column() {
        let keys = vec![super::ForeignKeyDescription {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
        }];
        let target = foreign_key_target(&keys, "customer_id").expect("single FK column");
        assert_eq!(target.referenced_table, "customers");
        assert_eq!(target.referenced_column, "id");
        assert!(foreign_key_target(&keys, "missing").is_none());
        let ambiguous = vec![
            keys[0].clone(),
            super::ForeignKeyDescription {
                column: "customer_id".into(),
                referenced_table: "archived_customers".into(),
                referenced_column: "id".into(),
            },
        ];
        assert!(foreign_key_target(&ambiguous, "customer_id").is_none());
    }

    #[test]
    fn continuation_buffer_reuses_the_single_statement_and_access_mode_gate() {
        use my_dbms_domain::AccessMode;

        let read = query_request("SELECT 1");
        assert!(validate_query_request(&read, AccessMode::ReadOnly).is_ok());
        assert!(validate_query_request(&read, AccessMode::ReadWrite).is_ok());

        let with = query_request("WITH x AS (SELECT 1) SELECT * FROM x");
        assert!(validate_query_request(&with, AccessMode::ReadOnly).is_ok());

        let two = query_request("SELECT 1; SELECT 2");
        assert_eq!(
            validate_query_request(&two, AccessMode::ReadWrite),
            Err(ConnectorError::InvalidQuery)
        );

        let write = query_request("DELETE FROM t");
        assert_eq!(
            validate_query_request(&write, AccessMode::ReadOnly),
            Err(ConnectorError::InvalidQuery)
        );
    }

    #[test]
    fn query_statement_accepts_read_keywords_case_insensitively() {
        for sql in [
            "SELECT 1",
            "select * from t",
            "WITH cte AS (SELECT 1) SELECT * FROM cte",
            "SHOW TABLES",
            "DESCRIBE users",
            "desc users",
            "EXPLAIN SELECT * FROM users",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "expected accept: {sql}"
            );
        }
    }

    #[test]
    fn query_statement_accepts_leading_comments_and_trailing_semicolon() {
        assert!(validate_query_statement("/* hello */ SELECT 1;", AccessMode::ReadWrite).is_ok());
        assert!(validate_query_statement("-- line note\nSELECT 1", AccessMode::ReadWrite).is_ok());
        assert!(
            validate_query_statement("# hash note\nSELECT 1 ; ", AccessMode::ReadWrite).is_ok()
        );
        assert!(
            validate_query_statement("SELECT 1 /* trailing */;", AccessMode::ReadWrite).is_ok()
        );
    }

    #[test]
    fn query_statement_rejects_writes_and_multiple_statements() {
        for sql in [
            "UPDATE users SET id = 1",
            "INSERT INTO users VALUES (1)",
            "DELETE FROM users",
            "DROP TABLE users",
            "TRUNCATE users",
            "ALTER TABLE users ADD COLUMN c INT",
            "CREATE TABLE t (id INT)",
            "ANALYZE TABLE users",
            "SET @x = 1",
            "CALL do_thing()",
            "SELECT 1; DROP TABLE users",
            "SELECT 1; SELECT 2",
            "",
            "   ",
            ";",
            "/* only a comment */",
            "SELECT 'unterminated",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadOnly).is_err(),
                "expected read-only reject: {sql}"
            );
        }
    }

    #[test]
    fn query_statement_read_write_accepts_writes_ddl_and_utilities() {
        for sql in [
            "UPDATE users SET id = 1",
            "INSERT INTO users VALUES (1)",
            "DELETE FROM users",
            "DROP TABLE users",
            "TRUNCATE users",
            "ALTER TABLE users ADD COLUMN c INT",
            "CREATE TABLE t (id INT)",
            "ANALYZE TABLE users",
            "EXPLAIN ANALYZE SELECT * FROM users",
            "SET @x = 1",
            "CALL do_thing()",
            "WITH c AS (SELECT 1) UPDATE t SET a = 1",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "expected read-write accept: {sql}"
            );
        }
        // The database context is owned by the tab: `USE` would only fight
        // the pooled connection, and stacked statements stay rejected.
        for sql in [
            "USE other_db",
            "use other_db",
            "SELECT 1; DROP TABLE users",
            "UPDATE users SET id = 1; SELECT 2",
            "",
            "SELECT 'unterminated",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_err(),
                "expected read-write reject: {sql}"
            );
        }
    }

    #[test]
    fn query_may_write_flags_only_possible_writes() {
        for sql in [
            "SELECT * FROM t",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "SHOW TABLES",
            "DESCRIBE t",
            "EXPLAIN SELECT * FROM t",
            "EXPLAIN ANALYZE SELECT * FROM t",
        ] {
            assert!(!super::query_may_write(sql), "expected read shape: {sql}");
        }
        for sql in [
            "UPDATE t SET a = 1",
            "WITH c AS (SELECT 1) DELETE FROM t",
            "ALTER TABLE t ADD COLUMN c INT",
            "CREATE TABLE t (id INT)",
            "DROP TABLE t",
            "ANALYZE TABLE t",
            "SET @x = 1",
            "EXPLAIN UPDATE t SET a = 1",
            "EXPLAIN ANALYZE UPDATE t SET a = 1",
            "EXPLAIN ANALYZE DELETE FROM t",
            "EXPLAIN ANALYZE INSERT INTO t VALUES (1)",
            "DESCRIBE ANALYZE UPDATE t SET a = 1",
            "DESC ANALYZE DELETE FROM t",
            "EXPLAIN ANALYZE WITH cte AS (SELECT 1) UPDATE t SET a = 1",
        ] {
            assert!(super::query_may_write(sql), "expected write shape: {sql}");
        }
        assert!(!super::query_may_write(";;;"));
    }

    #[test]
    fn write_touched_tables_only_names_certain_single_table_dml() {
        for (sql, table) in [
            ("UPDATE orders SET note = 'x' WHERE id = 1", "orders"),
            ("update `orders` set note = 'x'", "orders"),
            ("INSERT INTO orders (id) VALUES (1)", "orders"),
            ("INSERT IGNORE INTO orders SET id = 1", "orders"),
            ("REPLACE INTO orders VALUES (1)", "orders"),
            ("REPLACE IGNORE INTO orders VALUES (1)", "orders"),
            ("DELETE FROM orders WHERE id = 1", "orders"),
            (
                "DELETE FROM orders USE INDEX (primary) WHERE id = 1",
                "orders",
            ),
            ("/* note */ UPDATE orders SET note = 'x'", "orders"),
            ("# trailing comment\nUPDATE orders SET note = 'x'", "orders"),
            ("UPDATE orders SET note = 'x';", "orders"),
            ("UPDATE IGNORE orders SET note = 'x'", "orders"),
            ("UPDATE LOW_PRIORITY orders SET note = 'x'", "orders"),
            ("UPDATE LOW_PRIORITY IGNORE orders SET note = 'x'", "orders"),
            ("INSERT LOW_PRIORITY INTO orders VALUES (1)", "orders"),
            ("INSERT HIGH_PRIORITY INTO orders VALUES (1)", "orders"),
            ("INSERT DELAYED INTO orders VALUES (1)", "orders"),
            ("REPLACE LOW_PRIORITY INTO orders VALUES (1)", "orders"),
            ("REPLACE DELAYED INTO orders VALUES (1)", "orders"),
            ("DELETE LOW_PRIORITY FROM orders", "orders"),
            ("DELETE QUICK FROM orders", "orders"),
            ("DELETE IGNORE FROM orders", "orders"),
            ("DELETE QUICK IGNORE FROM orders", "orders"),
        ] {
            assert_eq!(
                super::write_touched_tables(sql).as_deref(),
                Some([table.to_owned()].as_slice()),
                "expected only {table}: {sql}"
            );
        }
    }

    #[test]
    fn write_touched_tables_falls_back_for_uncertain_statements() {
        // Each of these must leave the whole-database invalidation path in
        // place: a wrong single-table guess would retain a stale grid.
        for sql in [
            "ALTER TABLE orders ADD COLUMN c INT",
            "CREATE TABLE orders (id INT)",
            "DROP TABLE orders",
            "TRUNCATE TABLE orders",
            "ANALYZE TABLE orders",
            "WITH c AS (SELECT 1) UPDATE orders SET note = 'x'",
            "UPDATE orders JOIN customers SET orders.note = 'x'",
            "UPDATE orders, customers SET orders.note = 'x'",
            "UPDATE db.orders SET note = 'x'",
            "UPDATE `db`.`orders` SET note = 'x'",
            "UPDATE (SELECT 1) AS t SET note = 'x'",
            "DELETE t1 FROM orders t1 JOIN customers t2",
            "DELETE FROM orders, customers",
            "INSERT INTO orders VALUES (1); UPDATE customers SET note = 'x'",
            "/*!80000 UPDATE orders SET note = 'x' */",
            ";;;",
            "garbage",
        ] {
            assert_eq!(
                super::write_touched_tables(sql),
                None,
                "expected conservative fallback: {sql}"
            );
        }
    }

    #[test]
    fn query_is_ddl_marks_only_schema_definition_verbs() {
        for sql in [
            "CREATE TABLE t (id INT)",
            "alter table orders add column c int",
            "DROP TABLE IF EXISTS orders",
            "TRUNCATE TABLE orders",
            "RENAME TABLE orders TO orders_v2",
            "/* note */ ALTER TABLE `orders` ADD COLUMN c INT;",
        ] {
            assert!(super::query_is_ddl(sql), "expected DDL: {sql}");
            assert!(
                super::query_may_write(sql),
                "DDL must also be a write: {sql}"
            );
        }
        for sql in [
            "SELECT * FROM orders",
            "UPDATE orders SET note = 'x'",
            "INSERT INTO orders VALUES (1)",
            "DELETE FROM orders",
            "COMMIT",
            "ROLLBACK",
            "START TRANSACTION",
            "ANALYZE TABLE orders",
            "SET @x = 1",
            ";;;",
            "ALTER TABLE orders ADD COLUMN c INT; DROP TABLE orders",
        ] {
            assert!(!super::query_is_ddl(sql), "expected non-DDL: {sql}");
        }
    }

    #[test]
    fn ddl_touched_tables_names_only_certain_single_table_ddl() {
        for (sql, table) in [
            ("CREATE TABLE orders (id INT)", "orders"),
            ("create table if not exists `orders` (id INT)", "orders"),
            ("ALTER TABLE orders ADD COLUMN c INT", "orders"),
            ("alter table `orders` drop column c;", "orders"),
            ("DROP TABLE orders", "orders"),
            ("DROP TABLE IF EXISTS orders", "orders"),
            ("TRUNCATE TABLE orders", "orders"),
            ("/* note */ ALTER TABLE orders ADD COLUMN c INT", "orders"),
        ] {
            assert_eq!(
                super::ddl_touched_tables(sql).as_deref(),
                Some([table.to_owned()].as_slice()),
                "expected only {table}: {sql}"
            );
        }
        for sql in [
            "CREATE VIEW v AS SELECT 1",
            "CREATE INDEX idx ON orders (id)",
            "DROP INDEX idx ON orders",
            "ALTER TABLE db.orders ADD COLUMN c INT",
            "DROP TABLE t1, t2",
            "RENAME TABLE orders TO orders_v2",
            "/*!80000 ALTER TABLE orders ADD COLUMN c INT */",
            "ALTER TABLE orders ADD COLUMN c INT; DROP TABLE orders",
            "COMMIT",
            ";;;",
        ] {
            assert_eq!(
                super::ddl_touched_tables(sql),
                None,
                "expected conservative fallback: {sql}"
            );
        }
    }

    #[test]
    fn write_status_page_reports_affected_rows_and_insert_id() {
        let page = super::write_status_page(3, 0, 12, 200, 5, 7);
        assert_eq!(page.columns.len(), 1);
        assert_eq!(page.columns[0].name, "result");
        assert_eq!(page.rows.len(), 1);
        assert_eq!(
            page.rows[0][0],
            super::TableCellValue::Text {
                value: "OK, 3 rows affected (12 ms)".to_owned(),
                truncated: false,
            }
        );
        assert!(!page.has_more);

        let single = super::write_status_page(1, 42, 8, 200, 5, 7);
        assert_eq!(
            single.rows[0][0],
            super::TableCellValue::Text {
                value: "OK, 1 row affected, last insert id 42 (8 ms)".to_owned(),
                truncated: false,
            }
        );
    }

    #[test]
    fn query_statement_semicolons_inside_string_literals_are_allowed() {
        assert!(validate_query_statement(
            "SELECT * FROM t WHERE name = 'a;b'",
            AccessMode::ReadWrite
        )
        .is_ok());
        assert!(
            validate_query_statement("SELECT '--' , \"#x\" FROM t", AccessMode::ReadWrite).is_ok()
        );
        assert!(validate_query_statement("SELECT 'it''s;' FROM t;", AccessMode::ReadWrite).is_ok());
    }

    #[test]
    fn query_statement_survives_a_wall_of_semicolons_without_recursing() {
        // The previous recursive trailing-check built one heap copy per
        // separator and one stack frame per separator: a large paste of `;`
        // overflowed the stack. This must complete in a single linear pass
        // and reject the multi-statement text.
        let wall = format!("SELECT 1{}", ";".repeat(100_000));
        assert!(validate_query_statement(&wall, AccessMode::ReadWrite).is_err());

        let leading_wall = format!("{}SELECT 1", ";".repeat(100_000));
        assert!(validate_query_statement(&leading_wall, AccessMode::ReadWrite).is_err());

        let terminated = format!("SELECT {}", "1;".repeat(50_000));
        assert!(validate_query_statement(&terminated, AccessMode::ReadWrite).is_err());
    }

    #[test]
    fn query_statement_trailing_comments_may_contain_semicolons_and_quotes() {
        assert!(
            validate_query_statement("SELECT 1; -- it's fine ; really", AccessMode::ReadWrite)
                .is_ok()
        );
        assert!(
            validate_query_statement("SELECT 1; # hash ; note\n", AccessMode::ReadWrite).is_ok()
        );
        assert!(validate_query_statement(
            "SELECT 1; /* block ; with 'quotes' */",
            AccessMode::ReadWrite
        )
        .is_ok());
        assert!(validate_query_statement(
            "SELECT 1 -- comment ; without newline",
            AccessMode::ReadWrite
        )
        .is_ok());
    }

    #[test]
    fn query_statement_rejects_payload_after_trailing_separator() {
        for sql in [
            "SELECT 1; ''",
            "SELECT 1; ' '",
            "SELECT 1; 'abc'",
            "SELECT 1; /* open",
            "SELECT 1; SELECT 2 -- note",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_err(),
                "expected reject: {sql}"
            );
        }
    }

    #[test]
    fn query_request_rejects_out_of_bounds_limits_and_oversized_text() {
        let mut request = query_request("SELECT 1");
        request.row_limit = 0;
        assert_eq!(
            validate_query_request(&request, AccessMode::ReadWrite),
            Err(ConnectorError::BoundExceeded {
                kind: "query row limit",
                maximum: MAX_QUERY_ROWS
            })
        );
        request.row_limit = MAX_QUERY_ROWS + 1;
        assert!(validate_query_request(&request, AccessMode::ReadWrite).is_err());
        request.row_limit = 25;
        request.sql = format!(
            "SELECT {}",
            "1".repeat(super::MAX_QUERY_TEXT_CHARACTERS + 1)
        );
        assert_eq!(
            validate_query_request(&request, AccessMode::ReadWrite),
            Err(ConnectorError::InvalidQuery)
        );
    }

    #[test]
    fn result_type_names_map_to_decodable_kinds() {
        // These are the exact lowercase names SQLx reports for prepared
        // statement result columns, including the tunnel's VARBINARY quirk.
        let cases: [(&str, super::ColumnKind); 8] = [
            ("json", super::ColumnKind::Json),
            ("varchar", super::ColumnKind::Text),
            ("varbinary", super::ColumnKind::Bytes),
            ("blob", super::ColumnKind::Bytes),
            ("int unsigned", super::ColumnKind::UnsignedInteger),
            ("bigint", super::ColumnKind::SignedInteger),
            ("boolean", super::ColumnKind::Boolean),
            ("datetime", super::ColumnKind::DateTime),
        ];
        for (name, expected) in cases {
            assert_eq!(mysql_column_kind(name), expected, "kind for {name}");
        }
    }

    #[test]
    fn fallback_bytes_prefer_utf8_text_and_bound_previews() {
        assert_eq!(
            super::cell_value_from_bytes(b"plain text".to_vec()),
            TableCellValue::Text {
                value: "plain text".to_owned(),
                truncated: false
            }
        );
        match super::cell_value_from_bytes(vec![0xFF, 0xFE, 0x00]) {
            TableCellValue::Bytes { value, truncated } => {
                assert_eq!(value, vec![0xFF, 0xFE, 0x00]);
                assert!(!truncated);
            }
            other => panic!("expected bytes, got {other:?}"),
        }
    }

    #[test]
    fn fallback_text_bounds_long_values() {
        let long = "x".repeat(super::MAX_PREVIEW_CHARACTERS as usize + 10);
        match super::cell_value_from_text(long) {
            TableCellValue::Text { truncated, .. } => assert!(truncated),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn explain_result_cells_use_the_wider_bounded_preview() {
        assert_eq!(
            super::query_result_preview_limit("EXPLAIN FORMAT=JSON SELECT 1"),
            super::MAX_EXPLAIN_PREVIEW_CHARACTERS
        );
        assert_eq!(
            super::query_result_preview_limit("EXPLAIN ANALYZE FORMAT=JSON SELECT 1"),
            super::MAX_EXPLAIN_PREVIEW_CHARACTERS
        );
        for sql in ["SELECT 1", "UPDATE t SET a = 1", ";;;", "garbage"] {
            assert_eq!(
                super::query_result_preview_limit(sql),
                super::MAX_PREVIEW_CHARACTERS,
                "{sql}"
            );
        }

        let limit = super::MAX_EXPLAIN_PREVIEW_CHARACTERS;
        let (value, truncated) =
            super::bounded_text_preview_with_limit("x".repeat(limit as usize), limit);
        assert!(!truncated);
        assert_eq!(value.len(), limit as usize);
        let (_, truncated) =
            super::bounded_text_preview_with_limit("x".repeat(limit as usize + 1), limit);
        assert!(truncated);
        let (_, truncated) = super::bounded_text_preview_with_limit(
            "x".repeat(limit as usize + 1),
            super::MAX_PREVIEW_CHARACTERS,
        );
        assert!(truncated);
    }

    #[test]
    fn bounded_text_preview_marks_only_character_overflow() {
        let bound = super::MAX_PREVIEW_CHARACTERS as usize;
        let (value, truncated) = super::bounded_text_preview("plain".to_owned());
        assert_eq!((value.as_str(), truncated), ("plain", false));
        let (value, truncated) = super::bounded_text_preview("x".repeat(bound));
        assert!(!truncated);
        assert_eq!(value.chars().count(), bound);
        let (value, truncated) = super::bounded_text_preview("x".repeat(bound + 1));
        assert!(truncated);
        assert_eq!(value.chars().count(), bound);
        // Multi-byte content longer than the bound in bytes but shorter in
        // characters must not be flagged: byte length alone is not overflow.
        let (value, truncated) = super::bounded_text_preview("é".repeat(600));
        assert!(!truncated);
        assert_eq!(value.chars().count(), 600);
        let (value, truncated) = super::bounded_text_preview("é".repeat(bound + 1));
        assert!(truncated);
        assert_eq!(value.chars().count(), bound);
    }

    #[test]
    fn column_kinds_parse_once_matches_per_column_parse() {
        let columns = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint unsigned".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "note".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let kinds = super::column_kinds(&columns);
        assert_eq!(
            kinds,
            columns
                .iter()
                .map(|column| mysql_column_kind(&column.data_type))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    #[ignore = "requires MYSQL_TEST_HOST; exercises the live EXPLAIN and COUNT path"]
    async fn integration_count_rows_is_exact_and_respects_filters() {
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
            connect_timeout_secs: None,
            query_timeout_secs: None,
        };
        let explorer = MySqlExplorer::connect(&config)
            .await
            .expect("test database should connect");
        let database =
            std::env::var("MYSQL_TEST_DATABASE").expect("MYSQL_TEST_DATABASE must be set");
        let columns = explorer
            .describe_table(&database, "composite_pk")
            .await
            .expect("seeded table should describe");

        // Small seeded table: the optimizer estimate is far below the exact
        // count limit, so this must take the measured COUNT(*) branch.
        let mut request = request(25);
        let total = explorer
            .count_rows(&database, "composite_pk", &columns, &request)
            .await
            .expect("unfiltered count should succeed");
        assert!(total.is_exact, "a small table must be counted exactly");
        assert_eq!(total.value, 4);

        request.filters = vec![TableFilter {
            column: "tenant_id".to_owned(),
            operator: FilterOperator::Equal,
            value: Some("1".to_owned()),
            second_value: None,
        }];
        let filtered = explorer
            .count_rows(&database, "composite_pk", &columns, &request)
            .await
            .expect("filtered count should succeed");
        assert!(filtered.is_exact);
        assert_eq!(
            filtered.value, 2,
            "the count must describe the filtered set, not the whole table"
        );

        // Paging controls describe the page, never the matching set.
        request.offset = 2;
        let paged = explorer
            .count_rows(&database, "composite_pk", &columns, &request)
            .await
            .expect("count should ignore offset");
        assert_eq!(paged.value, filtered.value);

        // The estimate-first default answers from the optimizer alone and is
        // always marked approximate, even on a table small enough to count.
        let estimate = explorer
            .estimate_rows(&database, "composite_pk", &columns, &request)
            .await
            .expect("estimate should succeed");
        assert!(!estimate.is_exact);
    }

    #[tokio::test]
    #[ignore = "requires MYSQL_TEST_HOST; exercises live JSON and binary-flagged metadata"]
    async fn integration_execute_query_decodes_json_and_quirky_metadata() {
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
            connect_timeout_secs: None,
            query_timeout_secs: None,
        };
        let explorer = MySqlExplorer::connect(&config)
            .await
            .expect("test database should connect");
        let database =
            std::env::var("MYSQL_TEST_DATABASE").expect("MYSQL_TEST_DATABASE must be set");

        // Mirrors the reported failure: a WHERE on text plus JSON and text
        // projections whose metadata may arrive flagged BINARY via tunnels.
        let page = explorer
            .execute_query(
                &database,
                &query_request(
                    "SELECT id, name, utm_config FROM background_workflow WHERE name = 'test'",
                ),
            )
            .await
            .expect("ad-hoc read query should decode successfully");
        assert!(!page.columns.is_empty());
        assert!(page.rows.len() <= usize::try_from(page.page_size).unwrap_or(usize::MAX));
    }

    fn columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "display`name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    #[test]
    fn count_paths_share_one_query_and_keep_the_fast_footer_contract() {
        // Both the estimate-first default and the on-demand exact count must
        // describe the same filtered set with the same short timeout. The
        // footer may never wait longer than this for a number.
        assert_eq!(COUNT_QUERY_TIMEOUT, std::time::Duration::from_secs(5));
        assert_eq!(EXACT_COUNT_ROW_LIMIT, 1_000_000);
    }

    #[test]
    fn count_query_drops_paging_and_ordering_but_keeps_every_filter() {
        let unfiltered =
            super::build_count_query("tenant`archive", "order`items", &columns(), &[]).unwrap();
        assert_eq!(
            unfiltered.0,
            "SELECT COUNT(*) FROM `tenant``archive`.`order``items`"
        );
        assert!(unfiltered.1.is_empty());

        let filters = [
            TableFilter {
                column: "display`name".to_owned(),
                operator: FilterOperator::Contains,
                value: Some("ada".to_owned()),
                second_value: None,
            },
            TableFilter {
                column: "id".to_owned(),
                operator: FilterOperator::GreaterThan,
                value: Some("7".to_owned()),
                second_value: None,
            },
        ];
        let (sql, values) =
            super::build_count_query("tenant", "people", &columns(), &filters).unwrap();
        assert_eq!(
            sql,
            "SELECT COUNT(*) FROM `tenant`.`people` WHERE LOCATE(?, `display``name`) > 0 AND `id` > ?"
        );
        assert_eq!(values, vec!["ada", "7"]);
        assert!(!sql.contains("ORDER BY"));
        assert!(!sql.contains("LIMIT"));
        assert!(!sql.contains("OFFSET"));
    }

    #[test]
    fn count_predicate_is_identical_to_the_page_predicate() {
        // The count answers "how many rows does this view match", so any
        // divergence between the two WHERE clauses would silently describe a
        // different set than the one on screen.
        let mut request = request(25);
        request.filters = vec![TableFilter {
            column: "display`name".to_owned(),
            operator: FilterOperator::Contains,
            value: Some("ada".to_owned()),
            second_value: None,
        }];
        let page = build_page_query("tenant", "people", &columns(), &request, "`id`").unwrap();
        let (count_sql, count_values) =
            super::build_count_query("tenant", "people", &columns(), &request.filters).unwrap();

        let page_where = page.sql.split_once(" WHERE ").unwrap().1;
        let page_where = page_where.split_once(" ORDER BY ").unwrap().0;
        assert_eq!(count_sql.split_once(" WHERE ").unwrap().1, page_where);
        assert_eq!(count_values, page.filter_values);
    }

    #[test]
    fn count_query_rejects_an_unknown_or_unsupported_filter_column() {
        let unknown = [TableFilter {
            column: "nope".to_owned(),
            operator: FilterOperator::Contains,
            value: Some("x".to_owned()),
            second_value: None,
        }];
        assert!(super::build_count_query("tenant", "people", &columns(), &unknown).is_err());

        let unsupported = [TableFilter {
            column: "id".to_owned(),
            operator: FilterOperator::Contains,
            value: Some("x".to_owned()),
            second_value: None,
        }];
        assert!(super::build_count_query("tenant", "people", &columns(), &unsupported).is_err());
    }

    #[test]
    fn in_list_parsing_tolerates_optional_parentheses_spacing_and_quotes() {
        let cases: &[(&str, &[&str])] = &[
            ("a,b,c", &["a", "b", "c"]),
            ("(a,b,c)", &["a", "b", "c"]),
            ("(a, b, c)", &["a", "b", "c"]),
            ("  ( a ,  b )  ", &["a", "b"]),
            ("(a,b", &["a", "b"]),
            ("a,b)", &["a", "b"]),
            ("single", &["single"]),
            ("(single)", &["single"]),
            ("('a', 'b')", &["a", "b"]),
            ("(\"a\", \"b\")", &["a", "b"]),
            ("'a,b', c", &["a,b", "c"]),
            ("it's, won't", &["it's", "won't"]),
            ("a,,b,", &["a", "b"]),
            (", ,", &[]),
            ("", &[]),
            ("()", &[]),
            ("(  )", &[]),
            ("''", &[""]),
        ];
        for (input, expected) in cases {
            assert_eq!(
                super::parse_in_list(input),
                expected.to_vec(),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn in_list_predicates_bind_each_item_natively() {
        let cols = columns();
        let in_request =
            |column: &str, operator: FilterOperator, value: Option<&str>| TableBrowseRequest {
                offset: 0,
                page_size: 25,
                sort: None,
                filters: vec![TableFilter {
                    column: column.to_owned(),
                    operator,
                    value: value.map(str::to_owned),
                    second_value: None,
                }],
                default_sort: None,
            };
        let query = in_request("id", FilterOperator::In, Some("(1, 2, 3)"));
        let plan =
            super::build_page_query("tenant", "people", &cols, &query, "`id`").expect("IN builds");
        assert!(plan.sql.contains("`id` IN (?, ?, ?)"), "got: {}", plan.sql);
        assert_eq!(plan.filter_values, vec!["1", "2", "3"]);
        let query = in_request("display`name", FilterOperator::In, Some("ada, grace"));
        let plan = super::build_page_query("tenant", "people", &cols, &query, "`id`")
            .expect("IN builds on text");
        assert!(
            plan.sql.contains("`display``name` IN (?, ?)"),
            "got: {}",
            plan.sql
        );
        assert_eq!(plan.filter_values, vec!["ada", "grace"]);
        let query = in_request("id", FilterOperator::NotIn, Some("7,8"));
        let plan = super::build_page_query("tenant", "people", &cols, &query, "`id`")
            .expect("NOT IN builds");
        assert!(plan.sql.contains("`id` NOT IN (?, ?)"), "got: {}", plan.sql);
        assert_eq!(plan.filter_values, vec!["7", "8"]);
        // Empty and second-value shapes never reach SQL through validated
        // requests; the shared builder still degrades safely for direct
        // count-path callers instead of emitting `IN ()`.
        let query = in_request("id", FilterOperator::In, Some(""));
        assert!(super::build_page_query("tenant", "people", &cols, &query, "`id`").is_err());
        let query = in_request("id", FilterOperator::In, None);
        assert!(super::build_page_query("tenant", "people", &cols, &query, "`id`").is_err());
        let mut second_value_request = request(25);
        second_value_request.filters = vec![TableFilter {
            column: "id".to_owned(),
            operator: FilterOperator::In,
            value: Some("1".to_owned()),
            second_value: Some("2".to_owned()),
        }];
        assert_eq!(
            super::validate_page_request(&second_value_request),
            Err(ConnectorError::InvalidBrowseRequest)
        );
        let oversized = (0..=super::MAX_IN_LIST_ITEMS)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let query = in_request("id", FilterOperator::In, Some(&oversized));
        assert!(super::build_page_query("tenant", "people", &cols, &query, "`id`").is_err());
    }

    #[test]
    fn create_table_sql_query_quotes_identifiers() {
        assert_eq!(
            build_create_table_sql_query("tenant`archive", "order`items").unwrap(),
            "SHOW CREATE TABLE `tenant``archive`.`order``items`"
        );
        assert!(build_create_table_sql_query("", "orders").is_err());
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
    fn rendered_page_sql_inlines_filters_sort_limit_and_offset() {
        let mut columns = columns();
        columns[1].name = "display?`name".to_owned();
        let request = TableBrowseRequest {
            offset: 50,
            page_size: 25,
            sort: Some(TableSort {
                column: columns[1].name.clone(),
                direction: SortDirection::Ascending,
            }),
            filters: vec![
                TableFilter {
                    column: columns[1].name.clone(),
                    operator: FilterOperator::Contains,
                    value: Some("O'Reilly\\path\n".to_owned()),
                    second_value: None,
                },
                TableFilter {
                    column: "id".to_owned(),
                    operator: FilterOperator::GreaterThan,
                    value: Some("7".to_owned()),
                    second_value: None,
                },
            ],
            default_sort: None,
        };

        assert_eq!(
            render_page_sql("tenant`archive", "order`items", &columns, &request).unwrap(),
            "SELECT `id`, `display?``name` FROM `tenant``archive`.`order``items` WHERE LOCATE('O''Reilly\\\\path\n', `display?``name`) > 0 AND `id` > '7' ORDER BY `order``items`.`display?``name` ASC LIMIT 25 OFFSET 50"
        );
    }

    fn multi_sort_columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "tenant_id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "event`time".to_owned(),
                data_type: "datetime(6)".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    #[test]
    fn multi_sort_order_by_is_qualified_ordered_and_byte_exact() {
        let columns = multi_sort_columns();
        let mut request = request(25);
        request.sort = Some(TableSort {
            column: "tenant_id".to_owned(),
            direction: SortDirection::Ascending,
        });
        let extras = [
            TableSort {
                column: "event`time".to_owned(),
                direction: SortDirection::Descending,
            },
            TableSort {
                column: "id".to_owned(),
                direction: SortDirection::Ascending,
            },
        ];
        let plan = super::build_page_query_with_sorts(
            "tenant",
            "events",
            &columns,
            &request,
            "`id`, `tenant_id`, `event``time`",
            &extras,
        )
        .expect("multi-sort query should build");
        assert_eq!(
            plan.sql,
            "SELECT `id`, `tenant_id`, `event``time` FROM `tenant`.`events` \
             ORDER BY `events`.`tenant_id` ASC, `events`.`event``time` DESC, `events`.`id` ASC \
             LIMIT ? OFFSET ?"
        );
        assert_eq!(
            plan.effective_sort,
            Some(TableSort {
                column: "tenant_id".to_owned(),
                direction: SortDirection::Ascending,
            }),
            "applied-sort reporting keeps the primary key"
        );
    }

    #[test]
    fn single_sort_fallback_is_byte_identical() {
        let columns = multi_sort_columns();
        let mut request = request(25);
        request.sort = Some(TableSort {
            column: "event`time".to_owned(),
            direction: SortDirection::Descending,
        });
        let projections = "`id`, `tenant_id`, `event``time`";
        let single = super::build_page_query("tenant", "events", &columns, &request, projections)
            .expect("single sort builds");
        let via_multi = super::build_page_query_with_sorts(
            "tenant",
            "events",
            &columns,
            &request,
            projections,
            &[],
        )
        .expect("empty extras build");
        assert_eq!(
            single.sql, via_multi.sql,
            "empty extras must be byte-identical"
        );
        assert_eq!(single.effective_sort, via_multi.effective_sort);
        assert_eq!(single.filter_values, via_multi.filter_values);
    }

    #[test]
    fn multi_sort_rejects_unknown_column_before_sql() {
        let columns = multi_sort_columns();
        let mut request = request(25);
        request.sort = Some(TableSort {
            column: "tenant_id".to_owned(),
            direction: SortDirection::Ascending,
        });
        let extras = [TableSort {
            column: "does_not_exist".to_owned(),
            direction: SortDirection::Descending,
        }];
        let error = super::build_page_query_with_sorts(
            "tenant", "events", &columns, &request, "`id`", &extras,
        )
        .expect_err("unknown secondary column must be rejected");
        assert!(matches!(
            error,
            ConnectorError::InvalidIdentifier { kind: "column" }
        ));
    }

    #[test]
    fn index_rows_group_into_ordered_composite_definitions() {
        let indexes = group_index_rows(vec![
            (
                "PRIMARY".to_owned(),
                "tenant_id".to_owned(),
                0,
                "BTREE".to_owned(),
                1,
                Some(40),
            ),
            (
                "PRIMARY".to_owned(),
                "id".to_owned(),
                0,
                "BTREE".to_owned(),
                2,
                Some(20),
            ),
            (
                "idx_email".to_owned(),
                "email".to_owned(),
                0,
                "BTREE".to_owned(),
                1,
                None,
            ),
        ]);

        assert_eq!(indexes.len(), 2);
        assert_eq!(indexes[0].name, "PRIMARY");
        assert!(indexes[0].is_primary);
        assert!(indexes[0].is_unique);
        assert_eq!(indexes[0].columns, ["tenant_id", "id"]);
        assert_eq!(
            indexes[0].cardinality,
            Some(40),
            "max of the per-column rows"
        );
        assert_eq!(indexes[1].name, "idx_email");
        assert!(!indexes[1].is_primary);
        assert_eq!(indexes[1].columns, ["email"]);
        assert_eq!(indexes[1].cardinality, None);
    }

    #[test]
    fn index_cardinality_aggregates_max_of_non_null_values_and_tolerates_all_null() {
        let indexes = group_index_rows(vec![
            (
                "idx_a".to_owned(),
                "col_a".to_owned(),
                1,
                "BTREE".to_owned(),
                1,
                None,
            ),
            (
                "idx_a".to_owned(),
                "col_b".to_owned(),
                1,
                "BTREE".to_owned(),
                2,
                Some(7),
            ),
            (
                "idx_b".to_owned(),
                "col_c".to_owned(),
                1,
                "BTREE".to_owned(),
                1,
                Some(9),
            ),
            (
                "idx_b".to_owned(),
                "col_d".to_owned(),
                1,
                "BTREE".to_owned(),
                2,
                Some(4),
            ),
            (
                "idx_b".to_owned(),
                "col_e".to_owned(),
                1,
                "BTREE".to_owned(),
                3,
                Some(11),
            ),
        ]);
        assert_eq!(indexes[0].cardinality, Some(7));
        assert_eq!(indexes[1].cardinality, Some(11));

        let all_null = group_index_rows(vec![
            (
                "idx_c".to_owned(),
                "x".to_owned(),
                1,
                "BTREE".to_owned(),
                1,
                None,
            ),
            (
                "idx_c".to_owned(),
                "y".to_owned(),
                1,
                "BTREE".to_owned(),
                2,
                None,
            ),
        ]);
        assert_eq!(
            all_null[0].cardinality, None,
            "an unanalyzed index must stay unreported instead of reporting zero"
        );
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
                second_value: None,
            }],
            default_sort: None,
        };
        let plan = build_page_query("tenant", "people", &columns(), &request, "`id`")
            .expect("known columns should build");

        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` WHERE LOCATE(?, `display``name`) > 0 ORDER BY `people`.`display``name` DESC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.filter_values, vec!["needle' OR 1=1"]);
        assert!(!plan.sql.contains("needle"));
    }

    #[test]
    fn cell_update_query_quotes_identifiers_and_reserves_values_for_binding() {
        let request = CellUpdateRequest {
            target_column: "display`name".to_owned(),
            primary_key_values: vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: "7' OR 1=1".to_owned(),
            }],
            new_value: Some("new' value".to_owned()),
        };
        let plan =
            build_cell_update_query("tenant", "people", &columns(), &["id".to_owned()], &request)
                .expect("valid cell update should build");
        assert_eq!(
            plan.sql,
            "UPDATE `tenant`.`people` SET `display``name` = ? WHERE `id` = ?"
        );
        assert!(!plan.sql.contains("7' OR 1=1"));
        assert!(!plan.sql.contains("new' value"));
    }

    #[test]
    fn cell_read_query_uses_complete_cast_and_primary_key_predicate() {
        let request = CellReadRequest {
            target_column: "display`name".to_owned(),
            primary_key_values: vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: "7' OR 1=1".to_owned(),
            }],
        };
        let plan =
            build_cell_read_query("tenant", "people", &columns(), &["id".to_owned()], &request)
                .expect("valid cell read should build");
        assert_eq!(
            plan.sql,
            "SELECT IF(COALESCE(OCTET_LENGTH(CAST(`display``name` AS CHAR)), 0) > 16777216, NULL, CAST(`display``name` AS CHAR)), COALESCE(OCTET_LENGTH(CAST(`display``name` AS CHAR)), 0) FROM `tenant`.`people` WHERE `id` = ? LIMIT 1"
        );
        assert!(!plan.sql.contains("7' OR 1=1"));
    }

    #[test]
    fn complete_cell_reads_share_identity_and_value_bounds() {
        let request = CellReadRequest {
            target_column: "display`name".to_owned(),
            primary_key_values: vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: "7".to_owned(),
            }],
        };
        assert!(validate_cell_read_request(&request).is_ok());
        assert!(validate_cell_read_request(&CellReadRequest {
            target_column: String::new(),
            primary_key_values: request.primary_key_values,
        })
        .is_err());
    }

    #[test]
    fn cell_update_requires_the_complete_ordered_primary_key() {
        let request = CellUpdateRequest {
            target_column: "display`name".to_owned(),
            primary_key_values: vec![PrimaryKeyValue {
                column: "other".to_owned(),
                value: "7".to_owned(),
            }],
            new_value: None,
        };
        assert!(matches!(
            build_cell_update_query("tenant", "people", &columns(), &["id".to_owned()], &request),
            Err(ConnectorError::InvalidCellUpdate)
        ));
        assert!(validate_cell_update_request(&request).is_ok());
    }

    #[test]
    fn row_delete_builds_one_parameterized_statement_per_row() {
        let request = RowDeleteRequest {
            rows: vec![
                vec![primary_key("id", "7' OR 1=1")],
                vec![primary_key("id", "9")],
            ],
        };
        let plans = build_row_delete_statements(
            "tenant",
            "people",
            &columns(),
            &["id".to_owned()],
            &request,
        )
        .expect("valid row delete should build");
        assert_eq!(plans.len(), 2);
        for plan in &plans {
            assert_eq!(plan.sql, "DELETE FROM `tenant`.`people` WHERE `id` = ?");
        }
    }

    #[test]
    fn preview_row_delete_quotes_literals_per_row() {
        let request = RowDeleteRequest {
            rows: vec![
                vec![primary_key("id", "7' OR 1=1")],
                vec![primary_key("id", "9")],
            ],
        };
        assert_eq!(
            preview_row_delete_sql("tenant", "people", &columns(), &["id".to_owned()], &request),
            Ok(vec![
                "DELETE FROM `tenant`.`people` WHERE `id` = '7'' OR 1=1'".to_owned(),
                "DELETE FROM `tenant`.`people` WHERE `id` = '9'".to_owned(),
            ])
        );
    }

    #[test]
    fn preview_cell_update_renders_null_escapes_and_question_mark_identifiers() {
        let mut cols = columns();
        cols.push(keyed_column("why?", ""));
        let request = CellUpdateRequest {
            target_column: "why?".to_owned(),
            primary_key_values: vec![primary_key("id", "5")],
            new_value: None,
        };
        assert_eq!(
            preview_cell_update_sql("tenant", "people", &cols, &["id".to_owned()], &request),
            Ok("UPDATE `tenant`.`people` SET `why?` = NULL WHERE `id` = '5'".to_owned())
        );
        let request = CellUpdateRequest {
            new_value: Some("a'b\\c\nd?".to_owned()),
            ..request
        };
        assert_eq!(
            preview_cell_update_sql("tenant", "people", &cols, &["id".to_owned()], &request),
            Ok(
                "UPDATE `tenant`.`people` SET `why?` = 'a''b\\\\c\\nd?' WHERE `id` = '5'"
                    .to_owned()
            )
        );
    }

    #[test]
    fn preview_renders_binary_values_as_hex_literals() {
        assert_eq!(sql_literal(Some("a\u{0}\u{1}")), "X'610001'");
        assert_eq!(sql_literal(None), "NULL");
        assert_eq!(render_statement_preview("? ?", &[Some("x")]), None);
        assert_eq!(render_statement_preview("?", &[Some("x"), None]), None);
    }

    #[test]
    fn preview_cell_update_uses_composite_primary_key_in_declared_order() {
        let composite = vec![
            keyed_column("tenant_id", "PRI"),
            keyed_column("id", "PRI"),
            keyed_column("note", ""),
        ];
        let request = CellUpdateRequest {
            target_column: "note".to_owned(),
            primary_key_values: vec![primary_key("tenant_id", "7"), primary_key("id", "9")],
            new_value: Some("hi".to_owned()),
        };
        assert_eq!(
            preview_cell_update_sql(
                "tenant",
                "people",
                &composite,
                &["tenant_id".to_owned(), "id".to_owned()],
                &request
            ),
            Ok(
                "UPDATE `tenant`.`people` SET `note` = 'hi' WHERE `tenant_id` = '7' AND `id` = '9'"
                    .to_owned()
            )
        );
    }

    #[test]
    fn preview_rejects_tables_without_a_primary_key() {
        let no_pk = vec![keyed_column("id", ""), keyed_column("note", "")];
        let request = CellUpdateRequest {
            target_column: "note".to_owned(),
            primary_key_values: vec![primary_key("id", "1")],
            new_value: None,
        };
        assert!(preview_cell_update_sql("tenant", "people", &no_pk, &[], &request).is_err());
        let delete = RowDeleteRequest {
            rows: vec![vec![primary_key("id", "1")]],
        };
        assert!(preview_row_delete_sql("tenant", "people", &no_pk, &[], &delete).is_err());
    }

    #[test]
    fn row_count_guard_accepts_only_exactly_one_row() {
        assert_eq!(require_single_row_affected(1), Ok(()));
        for actual in [0, 2] {
            assert_eq!(
                require_single_row_affected(actual),
                Err(ConnectorError::RowCountMismatch {
                    expected: 1,
                    actual
                })
            );
        }
    }

    #[test]
    fn row_delete_query_requires_the_complete_ordered_primary_key_per_row() {
        let request = RowDeleteRequest {
            rows: vec![vec![primary_key("other", "7")]],
        };
        assert!(matches!(
            build_row_delete_statements(
                "tenant",
                "people",
                &columns(),
                &["id".to_owned()],
                &request
            ),
            Err(ConnectorError::InvalidCellUpdate)
        ));
        assert!(validate_row_delete_request(&request).is_ok());
    }

    #[test]
    fn row_delete_request_rejects_empty_or_over_bound_row_counts() {
        assert_eq!(
            validate_row_delete_request(&RowDeleteRequest { rows: vec![] }),
            Err(ConnectorError::InvalidRowDelete)
        );
        let too_many: Vec<Vec<PrimaryKeyValue>> = (1..=(MAX_ROW_DELETE_COUNT + 1))
            .map(|index| vec![primary_key("id", &index.to_string())])
            .collect();
        assert_eq!(
            validate_row_delete_request(&RowDeleteRequest { rows: too_many }),
            Err(ConnectorError::InvalidRowDelete)
        );
        let valid: Vec<Vec<PrimaryKeyValue>> = (1..=MAX_ROW_DELETE_COUNT)
            .map(|index| vec![primary_key("id", &index.to_string())])
            .collect();
        assert_eq!(
            validate_row_delete_request(&RowDeleteRequest { rows: valid }),
            Ok(())
        );
    }

    #[tokio::test]
    async fn read_only_explorer_rejects_row_delete_before_database_work() {
        let pool = sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://invalid:invalid@127.0.0.1:1/unused")
            .expect("lazy pool should parse without connecting");
        let explorer = MySqlExplorer::from_pool_with_access_mode(pool, AccessMode::ReadOnly);
        let error = explorer
            .delete_rows(
                "tenant",
                "people",
                &RowDeleteRequest {
                    rows: vec![vec![primary_key("id", "7")]],
                },
            )
            .await
            .expect_err("read-only policy must reject deletes");
        assert_eq!(error, ConnectorError::ReadOnly);
    }

    #[test]
    fn row_delete_guard_rejects_read_only_before_validation() {
        let error = guard_row_delete(
            AccessMode::ReadOnly,
            "tenant",
            "people",
            &RowDeleteRequest { rows: vec![] },
        )
        .expect_err("read-only policy must reject deletes before validation runs");
        assert_eq!(error, ConnectorError::ReadOnly);
    }

    #[tokio::test]
    async fn read_only_explorer_rejects_cell_update_before_database_work() {
        let pool = sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://invalid:invalid@127.0.0.1:1/unused")
            .expect("lazy pool should parse without connecting");
        let explorer = MySqlExplorer::from_pool_with_access_mode(pool, AccessMode::ReadOnly);
        let error = explorer
            .update_cell(
                "tenant",
                "people",
                &CellUpdateRequest {
                    target_column: "display`name".to_owned(),
                    primary_key_values: vec![PrimaryKeyValue {
                        column: "id".to_owned(),
                        value: "7".to_owned(),
                    }],
                    new_value: None,
                },
            )
            .await
            .expect_err("read-only policy must reject writes");
        assert_eq!(error, ConnectorError::ReadOnly);
    }

    #[tokio::test]
    async fn read_only_explorer_rejects_guarded_cell_update_before_database_work() {
        let pool = sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://invalid:invalid@127.0.0.1:1/unused")
            .expect("lazy pool should parse without connecting");
        let explorer = MySqlExplorer::from_pool_with_access_mode(pool, AccessMode::ReadOnly);
        let error = explorer
            .update_cell_guarded_with_columns(
                "tenant",
                "people",
                &columns(),
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "display`name".to_owned(),
                    primary_key_values: vec![primary_key("id", "7")],
                    new_value: Some("mine".to_owned()),
                },
                Some("loaded"),
                false,
            )
            .await
            .expect_err("read-only policy must reject the guarded write too");
        assert_eq!(error, ConnectorError::ReadOnly);
    }

    #[test]
    fn guarded_binary_read_uses_hex_and_raw_octet_length() {
        let columns = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "int".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "blob_data".to_owned(),
                data_type: "blob".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let request = CellReadRequest {
            target_column: "blob_data".to_owned(),
            primary_key_values: vec![primary_key("id", "7")],
        };
        let sql = build_cell_read_for_update_query(
            "tenant",
            "kitchen",
            &columns,
            &["id".to_owned()],
            &request,
        )
        .expect("binary guard read query")
        .sql;
        assert_eq!(
            sql,
            "SELECT IF(COALESCE(OCTET_LENGTH(`blob_data`), 0) > 16777216, NULL, HEX(`blob_data`)), COALESCE(OCTET_LENGTH(`blob_data`), 0) FROM `tenant`.`kitchen` WHERE `id` = ? LIMIT 1 FOR UPDATE"
        );
        assert!(!sql.contains("CAST("));
    }

    #[test]
    fn binary_guard_compares_decoded_hex_bytes_exactly() {
        let bytes = vec![0xde, 0xad, 0xbe, 0xef];
        assert_eq!(decode_hex_cell(Some("0xdeadbeef")), Some(bytes.clone()));
        assert_eq!(decode_hex_cell(Some("DEADBEEF")), Some(bytes.clone()));
        assert_eq!(hex_cell_literal(&bytes), "0xdeadbeef");
        assert_eq!(decode_hex_cell(None), None);
        assert_eq!(decode_hex_cell(Some("0xabc")), None);
        assert_eq!(decode_hex_cell(Some("0xzz")), None);
        assert_eq!(
            decode_hex_cell(Some("0xdeadbeef")),
            decode_hex_cell(Some("DEADBEEF"))
        );
        assert_ne!(
            decode_hex_cell(Some("0xdeadbeef")),
            decode_hex_cell(Some("0xdeadbe00"))
        );
        assert!(guarded_value_unchanged(
            true,
            Some("DEADBEEF"),
            Some("0xdeadbeef")
        ));
        assert!(!guarded_value_unchanged(
            true,
            Some("CAFEBABE"),
            Some("0xdeadbeef")
        ));
        assert!(!guarded_value_unchanged(
            true,
            Some("CAFEBABE"),
            Some("not-hex")
        ));
        assert!(guarded_value_unchanged(true, None, None));
        assert_eq!(
            guarded_conflict_server(true, Some("CAFEBABE")),
            Some("0xcafebabe".to_owned())
        );
        assert_eq!(
            guarded_conflict_server(false, Some("plain")),
            Some("plain".to_owned())
        );
    }

    #[test]
    fn guarded_read_locks_the_reread_row_in_one_statement() {
        let request = CellReadRequest {
            target_column: "display`name".to_owned(),
            primary_key_values: vec![primary_key("id", "7")],
        };
        let locked = build_cell_read_for_update_query(
            "tenant",
            "people",
            &columns(),
            &["id".to_owned()],
            &request,
        )
        .expect("guarded read query");
        let plain =
            build_cell_read_query("tenant", "people", &columns(), &["id".to_owned()], &request)
                .expect("plain read query");
        assert_eq!(locked.sql, format!("{} FOR UPDATE", plain.sql));
        assert!(locked.sql.ends_with("WHERE `id` = ? LIMIT 1 FOR UPDATE"));
    }

    fn lazy_explorer() -> MySqlExplorer {
        let pool = sqlx::mysql::MySqlPoolOptions::new()
            .connect_lazy("mysql://invalid:invalid@127.0.0.1:1/unused")
            .expect("lazy pool should parse without connecting");
        MySqlExplorer::from_pool(pool)
    }

    #[tokio::test]
    async fn mysql_query_connection_id_stores_only_kill_query_range_ids() {
        let explorer = lazy_explorer();
        assert_eq!(explorer.last_query_connection_id(), None);

        explorer.remember_query_connection_id(1);
        assert_eq!(explorer.last_query_connection_id(), Some(1));
        explorer.remember_query_connection_id(u64::from(u32::MAX));
        assert_eq!(
            explorer.last_query_connection_id(),
            Some(u64::from(u32::MAX))
        );

        // Zero and values above the unsigned 32-bit range are never stored;
        // the previous good id is left intact.
        for invalid in [0_u64, u64::from(u32::MAX) + 1, u64::MAX] {
            explorer.remember_query_connection_id(invalid);
            assert_eq!(
                explorer.last_query_connection_id(),
                Some(u64::from(u32::MAX)),
                "id {invalid} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn mysql_query_connection_id_is_shared_across_explorer_clones() {
        let explorer = lazy_explorer();
        let clone = explorer.clone();
        explorer.remember_query_connection_id(4242);
        assert_eq!(clone.last_query_connection_id(), Some(4242));
        clone.remember_query_connection_id(4343);
        assert_eq!(explorer.last_query_connection_id(), Some(4343));
    }

    #[tokio::test]
    async fn remembering_connection_id_does_not_check_out_a_pool_connection() {
        let explorer = lazy_explorer();
        assert_eq!(explorer.open_connection_count(), 0);
        explorer.remember_query_connection_id(7);
        // The capture stores a scalar only; it never acquires or holds a pool
        // connection. The live capture path reuses the connection already
        // acquired by `execute_query_inner`, so neither path leaks the pool.
        assert_eq!(explorer.open_connection_count(), 0);
        assert_eq!(explorer.last_query_connection_id(), Some(7));
    }

    /// Documents the guarantee and limitation of the capture approach.
    ///
    /// Guarantee: after an ad-hoc query runs, the stored id is the server
    /// connection id of the exact pooled connection that executed it, so a
    /// single in-flight query can be cancelled with KILL QUERY.
    /// Limitation: the id is a last-writer-wins snapshot per profile. It is
    /// only populated once a query has run, concurrent queries can overwrite
    /// it, and after completion the pool may reuse the id for other work. It
    /// is deliberately not returned in any exported query record (Swift ABI).
    #[tokio::test]
    async fn mysql_query_connection_id_capture_guarantee_and_limitation() {
        let explorer = lazy_explorer();
        assert_eq!(
            explorer.last_query_connection_id(),
            None,
            "no id exists before the first ad-hoc query"
        );
        explorer.remember_query_connection_id(101);
        assert_eq!(explorer.last_query_connection_id(), Some(101));
        explorer.remember_query_connection_id(202);
        assert_eq!(
            explorer.last_query_connection_id(),
            Some(202),
            "the most recent query's connection wins"
        );
    }

    #[test]
    fn preview_alias_cannot_change_numeric_sort_semantics() {
        let mut request = request(25);
        request.sort = Some(TableSort {
            column: "id".to_owned(),
            direction: SortDirection::Descending,
        });

        let columns = columns();
        let plan = build_page_query(
            "tenant",
            "people",
            &columns,
            &request,
            &super::preview_projections(&columns),
        )
        .expect("known numeric sort should build");

        assert!(plan
            .sql
            .contains("ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"));
        assert!(!plan.sql.contains("ORDER BY `id` DESC"));
    }

    /// A table shaped like the export cases that matter: one primary key, one
    /// large text column, and one large JSON column.
    fn export_columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint unsigned".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "longtext".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "document".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "tenant".to_owned(),
                data_type: "varchar(64)".to_owned(),
                nullable: false,
                column_key: "MUL".to_owned(),
                is_auto_increment: false,
            },
        ]
    }

    fn export_request(after: Option<Vec<PrimaryKeyValue>>) -> TableExportRequest {
        TableExportRequest {
            after_primary_key: after,
            offset: 0,
            page_size: 200,
        }
    }

    #[test]
    fn export_projection_never_bounds_a_column() {
        // The regression this fixes: the browse projection wraps large values
        // in LEFT(..., 1025), which silently shortened every exported file.
        let columns = export_columns();
        assert_eq!(
            full_projections(&columns),
            "`id`, `payload`, `document`, `tenant`"
        );
        // The browse projection, by contrast, does bound them.
        assert!(preview_projections(&columns).contains("LEFT(`payload`, 1025)"));
    }

    #[test]
    fn export_query_pages_by_primary_key_without_an_offset_bound() {
        let columns = export_columns();
        let request = export_request(None);
        let plan = build_export_query("shop", "orders", &columns, &["id".to_owned()], &request)
            .expect("keyset export builds");

        assert!(plan.uses_keyset_paging);
        assert!(plan.cursor_values.is_empty());
        assert_eq!(
            plan.sql,
            "SELECT `id`, `payload`, `document`, `tenant` FROM `shop`.`orders` \
             ORDER BY `id` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.cursor_column_indexes, vec![(0, "id".to_owned())]);
    }

    #[test]
    fn export_query_resumes_strictly_after_the_cursor() {
        let cursor = vec![PrimaryKeyValue {
            column: "id".to_owned(),
            value: "42".to_owned(),
        }];
        let columns = export_columns();
        let request = export_request(Some(cursor));
        let plan = build_export_query("shop", "orders", &columns, &["id".to_owned()], &request)
            .expect("keyset export builds");

        assert!(plan.sql.contains("WHERE (`id`) > (?)"));
        assert!(plan.sql.contains("ORDER BY `id` ASC"));
        assert_eq!(plan.cursor_values, ["42"]);
    }

    #[test]
    fn export_query_orders_and_compares_a_composite_key_as_a_tuple() {
        let columns = vec![
            ColumnDescription {
                name: "tenant".to_owned(),
                data_type: "varchar(64)".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint unsigned".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
        ];
        let cursor = vec![
            PrimaryKeyValue {
                column: "tenant".to_owned(),
                value: "acme".to_owned(),
            },
            PrimaryKeyValue {
                column: "id".to_owned(),
                value: "7".to_owned(),
            },
        ];
        let request = export_request(Some(cursor));
        let plan = build_export_query(
            "shop",
            "orders",
            &columns,
            &["tenant".to_owned(), "id".to_owned()],
            &request,
        )
        .expect("composite keyset export builds");

        assert_eq!(
            plan.sql,
            "SELECT `tenant`, `id` FROM `shop`.`orders` WHERE (`tenant`, `id`) > (?, ?) \
             ORDER BY `tenant` ASC, `id` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.cursor_values, ["acme", "7"]);
        assert_eq!(
            plan.cursor_column_indexes,
            vec![(0, "tenant".to_owned()), (1, "id".to_owned())]
        );
    }

    #[test]
    fn export_query_rejects_a_cursor_whose_columns_do_not_match_the_key() {
        let wrong_order = vec![
            PrimaryKeyValue {
                column: "id".to_owned(),
                value: "1".to_owned(),
            },
            PrimaryKeyValue {
                column: "tenant".to_owned(),
                value: "acme".to_owned(),
            },
        ];
        let columns = export_columns();
        let request = export_request(Some(wrong_order));
        assert_eq!(
            build_export_query("shop", "orders", &columns, &["id".to_owned()], &request).err(),
            Some(ConnectorError::InvalidBrowseRequest)
        );

        let unknown_column = vec![PrimaryKeyValue {
            column: "missing".to_owned(),
            value: "1".to_owned(),
        }];
        let request = export_request(Some(unknown_column));
        assert_eq!(
            build_export_query("shop", "orders", &columns, &["id".to_owned()], &request).err(),
            Some(ConnectorError::InvalidBrowseRequest)
        );
    }

    #[test]
    fn export_query_passes_a_table_without_a_primary_key() {
        // A keyless table cannot be keyset-paged. Offset paging is unstable
        // under concurrent writes, but refusing to export would be worse, so
        // the export stays available and reports no cursor.
        let mut columns = export_columns();
        columns[0].column_key = String::new();
        let request = export_request(None);
        let plan = build_export_query("shop", "events", &columns, &[], &request)
            .expect("keyless export builds");

        assert!(!plan.uses_keyset_paging);
        assert!(!plan.sql.contains("ORDER BY"));
        assert!(!plan.sql.contains("WHERE"));
        assert!(plan.cursor_column_indexes.is_empty());
    }

    #[test]
    fn export_query_falls_back_to_offset_paging_for_a_binary_primary_key() {
        // A hex-encoded byte cursor cannot be bound back against a binary key:
        // MySQL compares the text's bytes ("00abff") against the column's raw
        // bytes and picks the wrong lower bound, so a binary-keyed export would
        // skip or duplicate rows. Offset paging keeps every row instead.
        let binary_key = ColumnDescription {
            name: "token".to_owned(),
            data_type: "varbinary(16)".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: false,
        };
        let request = export_request(Some(vec![PrimaryKeyValue {
            column: "token".to_owned(),
            value: "00abff".to_owned(),
        }]));
        let plan = build_export_query(
            "shop",
            "sessions",
            std::slice::from_ref(&binary_key),
            &["token".to_owned()],
            &request,
        )
        .expect("binary-key export builds");

        assert!(!plan.uses_keyset_paging);
        assert!(plan.cursor_values.is_empty());
        assert!(plan.cursor_column_indexes.is_empty());
        assert_eq!(
            plan.sql,
            "SELECT `token` FROM `shop`.`sessions` LIMIT ? OFFSET ?"
        );

        // A composite key falls back too if any one of its columns is binary.
        let composite = vec![
            ColumnDescription {
                name: "tenant".to_owned(),
                data_type: "varchar(64)".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "token".to_owned(),
                data_type: "blob".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
        ];
        let composite_request = export_request(None);
        let plan = build_export_query(
            "shop",
            "sessions",
            &composite,
            &["tenant".to_owned(), "token".to_owned()],
            &composite_request,
        )
        .expect("composite binary-key export builds");
        assert!(!plan.uses_keyset_paging);
        assert!(plan.cursor_column_indexes.is_empty());
        assert_eq!(
            plan.sql,
            "SELECT `tenant`, `token` FROM `shop`.`sessions` LIMIT ? OFFSET ?"
        );

        // Text and integer keys still take the keyset path unchanged.
        let columns = export_columns();
        let integer_request = export_request(None);
        let plan = build_export_query(
            "shop",
            "orders",
            &columns,
            &["id".to_owned()],
            &integer_request,
        )
        .expect("integer-key export builds");
        assert!(plan.uses_keyset_paging);
        assert_eq!(plan.cursor_column_indexes, vec![(0, "id".to_owned())]);
    }

    #[test]
    fn export_query_rejects_a_primary_key_that_metadata_does_not_confirm() {
        let columns = export_columns();
        let request = export_request(None);
        assert_eq!(
            build_export_query("shop", "orders", &columns, &["tenant".to_owned()], &request).err(),
            Some(ConnectorError::InvalidBrowseRequest)
        );
    }

    #[test]
    fn export_request_accepts_only_the_supported_page_sizes() {
        for page_size in ALLOWED_EXPORT_ROWS {
            let mut request = export_request(None);
            request.page_size = page_size;
            assert!(validate_export_request(&request).is_ok());
        }
        // Zero and anything past the ceiling report the bound; sizes inside the
        // ceiling that are not one of the offered page sizes report the shape.
        for page_size in [0, MAX_EXPORT_ROWS + 1] {
            let mut request = export_request(None);
            request.page_size = page_size;
            assert_eq!(
                validate_export_request(&request),
                Err(ConnectorError::BoundExceeded {
                    kind: "export row limit",
                    maximum: MAX_EXPORT_ROWS
                }),
                "expected bound reject: {page_size}"
            );
        }
        for page_size in [1, 24, 150] {
            let mut request = export_request(None);
            request.page_size = page_size;
            assert_eq!(
                validate_export_request(&request),
                Err(ConnectorError::InvalidBrowseRequest),
                "expected shape reject: {page_size}"
            );
        }
        let mut oversized_offset = export_request(None);
        oversized_offset.offset = u64::MAX;
        assert_eq!(
            validate_export_request(&oversized_offset),
            Err(ConnectorError::InvalidBrowseRequest)
        );
        assert_eq!(
            validate_export_request(&export_request(Some(Vec::new()))),
            Err(ConnectorError::InvalidBrowseRequest)
        );
    }

    #[test]
    fn export_cursor_reads_key_cells_in_key_order() {
        let row = vec![
            TableCellValue::UnsignedInteger(u64::MAX),
            TableCellValue::Text {
                value: "row".to_owned(),
                truncated: false,
            },
        ];
        assert_eq!(
            super::export_cursor_for_last_row(&row, &[(0, "id".to_owned())]),
            Ok(vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: u64::MAX.to_string(),
            }])
        );
        // A NULL key cannot address a row, so a page carrying one is refused
        // rather than silently resumed from the wrong place.
        assert_eq!(
            super::export_cursor_for_last_row(&[TableCellValue::Null], &[(0, "id".to_owned())]),
            Err(ConnectorError::InvalidBrowseRequest)
        );
    }

    #[test]
    fn export_cursor_renders_every_cell_kind_without_loss() {
        assert_eq!(
            cell_cursor_text(&TableCellValue::Boolean(true)).expect("bool"),
            "1"
        );
        assert_eq!(
            cell_cursor_text(&TableCellValue::SignedInteger(-9)).expect("signed"),
            "-9"
        );
        assert_eq!(
            cell_cursor_text(&TableCellValue::FloatingPoint(1.5)).expect("float"),
            "1.5"
        );
        assert_eq!(
            cell_cursor_text(&TableCellValue::Decimal("1.50".to_owned()).clone()).expect("decimal"),
            "1.50"
        );
        assert_eq!(
            cell_cursor_text(&TableCellValue::Date("2024-12-31".to_owned())).expect("date"),
            "2024-12-31"
        );
        assert_eq!(
            cell_cursor_text(&TableCellValue::Bytes {
                value: vec![0x00, 0xab, 0xff],
                truncated: false,
            })
            .expect("bytes"),
            "00abff"
        );
        // Truncation flags never reach a cursor: an export reads whole values.
        assert_eq!(
            cell_cursor_text(&TableCellValue::Text {
                value: "whole".to_owned(),
                truncated: true,
            })
            .expect("text"),
            "whole"
        );
    }

    #[test]
    fn export_page_timeout_widens_the_grid_budget_for_whole_rows() {
        let configured = Duration::from_secs(30);
        assert_eq!(
            super::export_page_query_timeout(configured),
            Duration::from_secs(120)
        );
    }

    #[test]
    fn page_projection_keeps_scalars_native_and_bounds_only_variable_values() {
        let projection_columns = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint unsigned".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "amount".to_owned(),
                data_type: "decimal(18,6)".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];

        let projections = preview_projections(&projection_columns);
        assert_eq!(
            mysql_column_kind("bigint unsigned"),
            super::ColumnKind::UnsignedInteger
        );
        assert_eq!(projection_for_column(&projection_columns[0]), "`id`");
        assert_eq!(projection_for_column(&projection_columns[1]), "`amount`");
        assert_eq!(
            projection_for_column(&projection_columns[2]),
            "LEFT(`payload`, 1025) AS `payload`"
        );
        assert_eq!(projection_for_column(&columns()[1]), "`display``name`");
        assert!(projections.contains("LEFT(`payload`, 1025) AS `payload`"));
    }

    #[test]
    fn variable_previews_report_exact_truncation_without_exceeding_bound() {
        let (text, truncated) = bounded_text_preview("a".repeat(1_025));
        assert!(truncated);
        assert_eq!(text.chars().count(), 1_024);

        let (bytes, truncated) = bounded_bytes_preview(vec![0_u8; 1_025]);
        assert!(truncated);
        assert_eq!(bytes.len(), 1_024);

        let (text, truncated) = bounded_text_preview("a".repeat(1_024));
        assert!(!truncated);
        assert_eq!(text.chars().count(), 1_024);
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
                    second_value: None,
                },
                TableFilter {
                    column: "display`name".to_owned(),
                    operator: FilterOperator::Contains,
                    value: Some("needle".to_owned()),
                    second_value: None,
                },
            ],
            default_sort: None,
        };
        let plan = build_page_query("tenant", "people", &columns(), &request, "`id`")
            .expect("known columns should build");

        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` WHERE `id` > ? AND LOCATE(?, `display``name`) > 0 ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.filter_values, vec!["10", "needle"]);
    }

    #[test]
    fn composite_primary_keys_do_not_trigger_auto_increment_default_sort() {
        let mut composite = columns();
        composite.push(ColumnDescription {
            name: "tenant_id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: false,
        });

        let default_request = request(25);
        let plan = build_page_query("tenant", "people", &composite, &default_request, "`id`")
            .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.effective_sort, None);

        let mut sorted = request(25);
        sorted.sort = Some(TableSort {
            column: "tenant_id".to_owned(),
            direction: SortDirection::Descending,
        });
        let plan = build_page_query("tenant", "people", &composite, &sorted, "`id`")
            .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `people`.`tenant_id` DESC LIMIT ? OFFSET ?"
        );
    }

    #[test]
    fn single_auto_increment_primary_key_sorts_descending_by_default() {
        let default_request = request(25);
        let plan = build_page_query("tenant", "people", &columns(), &default_request, "`id`")
            .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"
        );
        assert_eq!(
            plan.effective_sort,
            Some(TableSort {
                column: "id".to_owned(),
                direction: SortDirection::Descending,
            })
        );
    }

    #[test]
    fn single_non_auto_increment_primary_key_does_not_default_sort() {
        let non_auto_increment_pk = vec![ColumnDescription {
            name: "id".to_owned(),
            data_type: "char(36)".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: false,
        }];
        let default_request = request(25);
        let plan = build_page_query(
            "tenant",
            "people",
            &non_auto_increment_pk,
            &default_request,
            "`id`",
        )
        .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.effective_sort, None);
    }

    #[test]
    fn tables_without_primary_keys_use_heuristic_or_no_sort() {
        let with_timestamp_like_column = vec![
            ColumnDescription {
                name: "name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "created_at".to_owned(),
                data_type: "datetime(6)".to_owned(),
                nullable: false,
                column_key: "MUL".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "kind".to_owned(),
                data_type: "enum('context','other')".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let default_request = request(25);
        let plan = build_page_query(
            "tenant",
            "events",
            &with_timestamp_like_column,
            &default_request,
            "`name`",
        )
        .expect("known columns should build");
        assert_eq!(
            plan.sql,
            "SELECT `name` FROM `tenant`.`events` ORDER BY `events`.`created_at` DESC LIMIT ? OFFSET ?"
        );
        assert_eq!(
            plan.effective_sort,
            Some(TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Descending,
            })
        );

        let no_heuristic_match = vec![
            ColumnDescription {
                name: "notes".to_owned(),
                data_type: "longtext".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "blob".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "metadata".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let default_request = request(25);
        let plan = build_page_query(
            "tenant",
            "events",
            &no_heuristic_match,
            &default_request,
            "`payload`",
        )
        .expect("keyless tables with no matching heuristic should build without an ORDER BY");
        assert_eq!(
            plan.sql,
            "SELECT `payload` FROM `tenant`.`events` LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.effective_sort, None);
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
                    second_value: None,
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
    #[allow(clippy::too_many_lines)]
    fn advanced_filters_bind_values_and_enforce_column_kinds() {
        let mut typed_columns = columns();
        typed_columns.extend([
            ColumnDescription {
                name: "active".to_owned(),
                data_type: "boolean".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]);
        let plan_for = |column: &str,
                        operator: FilterOperator,
                        value: Option<&str>,
                        second_value: Option<&str>| {
            build_page_query(
                "tenant",
                "people",
                &typed_columns,
                &TableBrowseRequest {
                    offset: 0,
                    page_size: 25,
                    sort: None,
                    filters: vec![TableFilter {
                        column: column.to_owned(),
                        operator,
                        value: value.map(str::to_owned),
                        second_value: second_value.map(str::to_owned),
                    }],
                    default_sort: None,
                },
                "`id`",
            )
            .map(|plan| {
                (
                    plan.sql,
                    plan.filter_values
                        .into_iter()
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                )
            })
        };

        let contains = plan_for(
            "display`name",
            FilterOperator::DoesNotContain,
            Some("?"),
            None,
        )
        .expect("text filter builds");
        assert!(contains.0.contains("LOCATE(?, `display``name`) = 0"));
        assert_eq!(contains.1, vec!["?"]);
        let starts = plan_for("display`name", FilterOperator::StartsWith, Some("ab"), None)
            .expect("starts-with builds");
        assert!(starts
            .0
            .contains("LEFT(`display``name`, CHAR_LENGTH(?)) = ?"));
        assert_eq!(starts.1, vec!["ab", "ab"]);
        let ends = plan_for(
            "display`name",
            FilterOperator::DoesNotEndWith,
            Some("z"),
            None,
        )
        .expect("ends-with builds");
        assert!(ends
            .0
            .contains("RIGHT(`display``name`, CHAR_LENGTH(?)) <> ?"));
        assert_eq!(ends.1, vec!["z", "z"]);
        for (operator, fragment, bound_values) in [
            (
                FilterOperator::DoesNotStartWith,
                "LEFT(`display``name`, CHAR_LENGTH(?)) <> ?",
                2,
            ),
            (
                FilterOperator::EndsWith,
                "RIGHT(`display``name`, CHAR_LENGTH(?)) = ?",
                2,
            ),
            (
                FilterOperator::MatchesRegex,
                "REGEXP_LIKE(`display``name`, ?)",
                1,
            ),
            (
                FilterOperator::DoesNotMatchRegex,
                "NOT REGEXP_LIKE(`display``name`, ?)",
                1,
            ),
        ] {
            let plan = plan_for("display`name", operator, Some("needle"), None)
                .expect("text operator builds");
            assert!(plan.0.contains(fragment));
            assert_eq!(plan.1.len(), bound_values);
        }
        for (operator, fragment) in [
            (
                FilterOperator::IsEmpty,
                "CAST(`display``name` AS CHAR) = ''",
            ),
            (
                FilterOperator::IsNotEmpty,
                "CAST(`display``name` AS CHAR) <> ''",
            ),
        ] {
            assert!(plan_for("display`name", operator, None, None)
                .expect("empty text operator builds")
                .0
                .contains(fragment));
        }
        let between = plan_for("id", FilterOperator::Between, Some("10"), Some("20"))
            .expect("native range builds");
        assert!(between.0.contains("`id` BETWEEN ? AND ?"));
        assert_eq!(between.1, vec!["10", "20"]);
        assert!(
            plan_for("id", FilterOperator::NotBetween, Some("10"), Some("20"))
                .expect("native negative range builds")
                .0
                .contains("`id` NOT BETWEEN ? AND ?")
        );
        let json = plan_for(
            "payload",
            FilterOperator::JsonContains,
            Some("{\"x\":1}"),
            None,
        )
        .expect("JSON filter builds");
        assert!(json.0.contains("JSON_CONTAINS(`payload`, CAST(? AS JSON))"));
        assert_eq!(json.1, vec!["{\"x\":1}"]);
        for (operator, fragment) in [
            (
                FilterOperator::JsonDoesNotContain,
                "NOT JSON_CONTAINS(`payload`, CAST(? AS JSON))",
            ),
            (
                FilterOperator::HasJsonPath,
                "JSON_CONTAINS_PATH(`payload`, 'one', ?)",
            ),
            (
                FilterOperator::DoesNotHaveJsonPath,
                "NOT JSON_CONTAINS_PATH(`payload`, 'one', ?)",
            ),
        ] {
            assert!(plan_for("payload", operator, Some("$.x"), None)
                .expect("JSON operator builds")
                .0
                .contains(fragment));
        }
        assert!(plan_for("active", FilterOperator::IsTrue, None, None)
            .expect("boolean filter builds")
            .0
            .contains("`active` IS TRUE"));
        assert!(plan_for("active", FilterOperator::IsFalse, None, None)
            .expect("boolean negative filter builds")
            .0
            .contains("`active` IS FALSE"));

        assert!(matches!(
            plan_for("id", FilterOperator::Contains, Some("1"), None),
            Err(ConnectorError::InvalidBrowseRequest)
        ));
        assert!(matches!(
            plan_for("display`name", FilterOperator::IsTrue, None, None),
            Err(ConnectorError::InvalidBrowseRequest)
        ));
        assert!(matches!(
            plan_for("id", FilterOperator::Between, Some("1"), None),
            Err(ConnectorError::InvalidBrowseRequest)
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn advanced_filter_shapes_caps_and_kind_matrix_are_rejected() {
        let shape = |operator: FilterOperator, value: Option<&str>, second_value: Option<&str>| {
            let mut invalid = request(25);
            invalid.filters = vec![TableFilter {
                column: "id".to_owned(),
                operator,
                value: value.map(str::to_owned),
                second_value: second_value.map(str::to_owned),
            }];
            validate_page_request(&invalid)
        };
        for operator in [
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
            FilterOperator::MatchesRegex,
            FilterOperator::DoesNotMatchRegex,
            FilterOperator::In,
            FilterOperator::NotIn,
            FilterOperator::JsonContains,
            FilterOperator::JsonDoesNotContain,
            FilterOperator::HasJsonPath,
            FilterOperator::DoesNotHaveJsonPath,
        ] {
            assert_eq!(
                shape(operator, None, None),
                Err(ConnectorError::InvalidBrowseRequest),
                "{operator:?} requires a value"
            );
            assert_eq!(
                shape(operator, Some("x"), Some("y")),
                Err(ConnectorError::InvalidBrowseRequest),
                "{operator:?} rejects a second value"
            );
        }
        for operator in [
            FilterOperator::IsEmpty,
            FilterOperator::IsNotEmpty,
            FilterOperator::IsTrue,
            FilterOperator::IsFalse,
        ] {
            assert_eq!(
                shape(operator, Some("x"), None),
                Err(ConnectorError::InvalidBrowseRequest),
                "{operator:?} takes no value"
            );
            assert_eq!(
                shape(operator, None, Some("y")),
                Err(ConnectorError::InvalidBrowseRequest),
                "{operator:?} rejects a second value"
            );
        }
        assert_eq!(
            shape(FilterOperator::Between, Some("1"), None),
            Err(ConnectorError::InvalidBrowseRequest)
        );
        assert_eq!(
            shape(FilterOperator::NotBetween, None, Some("2")),
            Err(ConnectorError::InvalidBrowseRequest)
        );
        assert_eq!(
            shape(FilterOperator::Equal, Some("1"), Some("2")),
            Err(ConnectorError::InvalidBrowseRequest)
        );
        let mut overlong = request(25);
        overlong.filters = vec![TableFilter {
            column: "id".to_owned(),
            operator: FilterOperator::Between,
            value: Some("1".to_owned()),
            second_value: Some("x".repeat(super::MAX_FILTER_CHARACTERS + 1)),
        }];
        assert_eq!(
            validate_page_request(&overlong),
            Err(ConnectorError::InvalidBrowseRequest)
        );

        let mut typed_columns = columns();
        typed_columns.extend([
            ColumnDescription {
                name: "active".to_owned(),
                data_type: "tinyint(1)".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "payload".to_owned(),
                data_type: "json".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]);
        let mismatched = [
            (FilterOperator::StartsWith, "id"),
            (FilterOperator::EndsWith, "id"),
            (FilterOperator::MatchesRegex, "id"),
            (FilterOperator::IsEmpty, "id"),
            (FilterOperator::JsonContains, "display`name"),
            (FilterOperator::HasJsonPath, "id"),
            (FilterOperator::IsTrue, "display`name"),
            (FilterOperator::IsFalse, "id"),
        ];
        for (operator, column) in mismatched {
            let unknown = TableBrowseRequest {
                offset: 0,
                page_size: 25,
                sort: None,
                filters: vec![TableFilter {
                    column: column.to_owned(),
                    operator,
                    value: match operator {
                        FilterOperator::IsTrue
                        | FilterOperator::IsFalse
                        | FilterOperator::IsEmpty => None,
                        _ => Some("x".to_owned()),
                    },
                    second_value: None,
                }],
                default_sort: None,
            };
            assert!(
                build_page_query("tenant", "people", &typed_columns, &unknown, "`id`").is_err(),
                "{operator:?} on {column} must be rejected"
            );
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
                second_value: None,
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
            ("event_time", true),
            ("eventTime", true),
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
                column_key: if expected_match {
                    "MUL".to_owned()
                } else {
                    String::new()
                },
                is_auto_increment: false,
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
    fn heuristic_default_sort_ignores_unindexed_timestamp_like_columns() {
        for name in ["event_time", "eventTime", "time_created"] {
            let candidate = ColumnDescription {
                name: name.to_owned(),
                data_type: "datetime".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            };
            assert_eq!(super::heuristic_default_sort(&[candidate]), None);
        }
    }

    #[test]
    fn auto_increment_primary_key_sort_requires_exactly_one_auto_increment_pk_column() {
        let single_auto_increment = vec![ColumnDescription {
            name: "id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: true,
        }];
        assert_eq!(
            super::auto_increment_primary_key_sort(&single_auto_increment),
            Some(TableSort {
                column: "id".to_owned(),
                direction: SortDirection::Descending,
            })
        );

        let single_non_auto_increment = vec![ColumnDescription {
            name: "id".to_owned(),
            data_type: "char(36)".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: false,
        }];
        assert_eq!(
            super::auto_increment_primary_key_sort(&single_non_auto_increment),
            None
        );

        let composite_auto_increment = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "tenant_id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
        ];
        assert_eq!(
            super::auto_increment_primary_key_sort(&composite_auto_increment),
            None
        );

        let no_primary_key = vec![ColumnDescription {
            name: "name".to_owned(),
            data_type: "varchar(255)".to_owned(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }];
        assert_eq!(
            super::auto_increment_primary_key_sort(&no_primary_key),
            None
        );
    }

    #[test]
    fn effective_sort_priority_prefers_explicit_then_default_then_auto_increment_then_heuristic() {
        let table_columns = vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "name".to_owned(),
                data_type: "varchar(255)".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "created_at".to_owned(),
                data_type: "datetime".to_owned(),
                nullable: false,
                column_key: "MUL".to_owned(),
                is_auto_increment: false,
            },
        ];

        let auto_increment_pk_only = request(25);
        assert_eq!(
            super::resolve_effective_sort(&table_columns, &auto_increment_pk_only),
            Some(TableSort {
                column: "id".to_owned(),
                direction: SortDirection::Descending,
            }),
            "a single auto-increment primary key should outrank the timestamp heuristic"
        );

        let heuristic_only_columns = vec![table_columns[1].clone(), table_columns[2].clone()];
        assert_eq!(
            super::resolve_effective_sort(&heuristic_only_columns, &request(25)),
            Some(TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Descending,
            }),
            "the heuristic should apply when there is no single auto-increment primary key"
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
                column: "id".to_owned(),
                direction: SortDirection::Descending,
            }),
            "an unmatched default-sort column should fall through to the auto-increment tier"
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
    fn table_page_query_timeout_extends_only_for_explicit_sort() {
        let configured = Duration::from_secs(15);
        assert_eq!(
            super::table_page_query_timeout(&request(25), configured),
            Duration::from_secs(15)
        );

        let mut explicit = request(25);
        explicit.sort = Some(TableSort {
            column: "time_created".to_owned(),
            direction: SortDirection::Descending,
        });
        assert_eq!(
            super::table_page_query_timeout(&explicit, configured),
            Duration::from_secs(60)
        );

        let mut defaulted = request(25);
        defaulted.default_sort = explicit.sort;
        assert_eq!(
            super::table_page_query_timeout(&defaulted, configured),
            Duration::from_secs(15)
        );

        assert_eq!(COUNT_QUERY_TIMEOUT, Duration::from_secs(5));
    }

    #[test]
    fn default_timeout_constants_match_the_documented_budgets() {
        assert_eq!(super::DEFAULT_CONNECT_TIMEOUT_SECS, 10);
        assert_eq!(super::DEFAULT_QUERY_TIMEOUT_SECS, 15);
        assert_eq!(super::EXPLICIT_SORT_QUERY_TIMEOUT, Duration::from_secs(60));
    }

    #[test]
    fn table_page_query_timeout_preserves_configured_budgets_and_floors_explicit_sorts() {
        let custom = Duration::from_secs(17);
        assert_eq!(
            super::table_page_query_timeout(&request(25), custom),
            custom
        );

        let mut sorted = request(25);
        sorted.sort = Some(TableSort {
            column: "id".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert_eq!(
            super::table_page_query_timeout(&sorted, custom),
            Duration::from_secs(60)
        );

        let raised = Duration::from_secs(90);
        assert_eq!(super::table_page_query_timeout(&sorted, raised), raised);
    }

    #[test]
    fn effective_query_timeout_widens_only_substring_search_filters() {
        assert_eq!(super::CONTAINS_QUERY_TIMEOUT_MULTIPLIER, 3);
        let base = Duration::from_secs(7);
        let widened = Duration::from_secs(21);

        assert_eq!(super::effective_query_timeout(&[], base), base);
        assert_eq!(
            super::effective_query_timeout(
                &[TableFilter {
                    column: "payload".into(),
                    operator: FilterOperator::Equal,
                    value: Some("x".into()),
                    second_value: None,
                }],
                base
            ),
            base,
            "an ordinary filter keeps the configured budget"
        );
        for operator in [
            FilterOperator::Contains,
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
        ] {
            let filters = [TableFilter {
                column: "payload".into(),
                operator,
                value: Some("x".into()),
                second_value: None,
            }];
            assert_eq!(
                super::effective_query_timeout(&filters, base),
                widened,
                "{operator:?} gets three times the budget"
            );

            let mut request = request(25);
            request.filters = filters.to_vec();
            assert_eq!(super::table_page_query_timeout(&request, base), widened);
        }
    }

    #[test]
    fn count_timeout_keeps_the_five_second_base_for_ordinary_filters() {
        assert_eq!(COUNT_QUERY_TIMEOUT, Duration::from_secs(5));
        assert_eq!(
            CountTimeout::for_filters(&[]),
            CountTimeout(COUNT_QUERY_TIMEOUT)
        );
        for operator in [
            FilterOperator::Equal,
            FilterOperator::NotEqual,
            FilterOperator::In,
            FilterOperator::NotIn,
            FilterOperator::GreaterThan,
            FilterOperator::GreaterOrEqual,
            FilterOperator::LessThan,
            FilterOperator::LessOrEqual,
            FilterOperator::Between,
            FilterOperator::NotBetween,
            FilterOperator::IsEmpty,
            FilterOperator::IsNotEmpty,
            FilterOperator::IsTrue,
            FilterOperator::IsFalse,
            FilterOperator::MatchesRegex,
            FilterOperator::DoesNotMatchRegex,
            FilterOperator::JsonContains,
            FilterOperator::JsonDoesNotContain,
            FilterOperator::HasJsonPath,
            FilterOperator::DoesNotHaveJsonPath,
            FilterOperator::IsNull,
            FilterOperator::IsNotNull,
        ] {
            let filters = [TableFilter {
                column: "payload".into(),
                operator,
                value: Some("x".into()),
                second_value: None,
            }];
            assert_eq!(
                CountTimeout::for_filters(&filters),
                CountTimeout(Duration::from_secs(5)),
                "{operator:?} must keep the base count budget"
            );
        }
    }

    #[test]
    fn count_timeout_triples_for_every_substring_filter_operator() {
        let widened = CountTimeout(Duration::from_secs(15));
        assert_eq!(
            widened,
            CountTimeout(COUNT_QUERY_TIMEOUT * CONTAINS_QUERY_TIMEOUT_MULTIPLIER)
        );
        for operator in [
            FilterOperator::Contains,
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
        ] {
            let filters = [TableFilter {
                column: "payload".into(),
                operator,
                value: Some("x".into()),
                second_value: None,
            }];
            assert_eq!(
                CountTimeout::for_filters(&filters),
                widened,
                "{operator:?} must widen the count budget to 15s"
            );
        }
    }

    #[tokio::test]
    async fn all_three_count_waits_enforce_the_derived_budget() {
        // Every wait on the count path goes through `CountTimeout::wait`, so
        // the same filter-derived budget bounds the estimate EXPLAIN, the
        // connection acquire, and the exact COUNT fetch.
        let short = CountTimeout(Duration::from_millis(1));
        for operation in ["estimate rows", "acquire connection", "count rows"] {
            assert_eq!(
                short.wait(operation, std::future::pending::<()>()).await,
                Err(ConnectorError::OperationTimedOut { operation }),
                "the {operation} wait must enforce its count budget"
            );
        }
        assert_eq!(
            short.wait("count rows", std::future::ready(7)).await,
            Ok(7),
            "a completed wait must pass its value through"
        );
    }

    #[test]
    fn json_column_substring_predicates_bind_the_typed_value_exactly() {
        let columns = vec![typed_column("payload", "json")];
        let typed = "  key: \"value\"  ";
        for (operator, expected_clause, expected_values) in [
            (
                FilterOperator::Contains,
                " WHERE LOCATE(?, `payload`) > 0",
                vec![typed],
            ),
            (
                FilterOperator::StartsWith,
                " WHERE LEFT(`payload`, CHAR_LENGTH(?)) = ?",
                vec![typed, typed],
            ),
            (
                FilterOperator::EndsWith,
                " WHERE RIGHT(`payload`, CHAR_LENGTH(?)) = ?",
                vec![typed, typed],
            ),
        ] {
            let filters = [TableFilter {
                column: "payload".into(),
                operator,
                value: Some(typed.into()),
                second_value: None,
            }];
            let (clause, values) = super::build_filter_clause(&columns, &filters).unwrap();
            assert_eq!(clause, expected_clause);
            assert_eq!(values, expected_values, "{operator:?} binds typed bytes");
        }
    }

    #[test]
    fn connection_config_defaults_timeouts_to_none_meaning_connector_defaults_apply() {
        let config = ConnectionConfig {
            host: "db.example.test".into(),
            port: 3306,
            username: "person".into(),
            password: "super-secret".into(),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Required,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        };
        assert_eq!(config.connect_timeout_secs, None);
        assert_eq!(config.query_timeout_secs, None);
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
            connect_timeout_secs: None,
            query_timeout_secs: None,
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

    #[test]
    fn sqlx_connection_failures_classify_as_connection_failed() {
        assert_eq!(
            super::map_sqlx_error(
                &sqlx::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "connection reset"
                )),
                "fetch table page"
            ),
            ConnectorError::ConnectionFailed {
                operation: "fetch table page"
            }
        );
        assert_eq!(
            super::map_sqlx_error(&sqlx::Error::PoolTimedOut, "acquire connection"),
            ConnectorError::ConnectionFailed {
                operation: "acquire connection"
            }
        );
        assert_eq!(
            super::map_sqlx_error(&sqlx::Error::PoolClosed, "acquire connection"),
            ConnectorError::ConnectionFailed {
                operation: "acquire connection"
            }
        );
        assert_eq!(
            super::map_sqlx_error(&sqlx::Error::RowNotFound, "fetch table page"),
            ConnectorError::DatabaseOperation {
                operation: "fetch table page"
            }
        );
        assert_eq!(
            super::map_sqlx_error(
                &sqlx::Error::ColumnNotFound("id".to_owned()),
                "fetch table page"
            ),
            ConnectorError::DatabaseOperation {
                operation: "fetch table page"
            }
        );
    }

    #[test]
    fn pool_timed_out_saturation_is_a_timeout_not_a_dead_connection() {
        let saturated = PoolStateAtFailure { size: 4, idle: 0 };
        assert_eq!(
            map_sqlx_error_with_pool_state(
                &sqlx::Error::PoolTimedOut,
                "acquire connection",
                Some(saturated)
            ),
            ConnectorError::OperationTimedOut {
                operation: "acquire connection"
            }
        );
        // Below the cap, or with an idle connection available, the connect is
        // hanging on a dead network path: keep today's connection failure.
        for state in [
            PoolStateAtFailure { size: 3, idle: 0 },
            PoolStateAtFailure { size: 4, idle: 1 },
        ] {
            assert_eq!(
                map_sqlx_error_with_pool_state(
                    &sqlx::Error::PoolTimedOut,
                    "acquire connection",
                    Some(state)
                ),
                ConnectorError::ConnectionFailed {
                    operation: "acquire connection"
                },
                "state {state:?}"
            );
        }
        assert_eq!(
            map_sqlx_error_with_pool_state(&sqlx::Error::PoolTimedOut, "acquire connection", None),
            ConnectorError::ConnectionFailed {
                operation: "acquire connection"
            }
        );
        for error in [
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset",
            )),
        ] {
            assert_eq!(
                map_sqlx_error_with_pool_state(&error, "acquire connection", Some(saturated)),
                ConnectorError::ConnectionFailed {
                    operation: "acquire connection"
                }
            );
        }
    }

    #[test]
    fn liveness_ping_is_skipped_for_back_to_back_connections() {
        assert!(!should_liveness_ping(Duration::from_secs(29)));
        assert!(should_liveness_ping(LIVENESS_PING_IDLE_THRESHOLD));
        assert!(should_liveness_ping(Duration::from_secs(31)));
        assert!(ping_succeeded(&Ok(Ok(()))));
        assert!(!ping_succeeded::<()>(&Ok(Err(sqlx::Error::PoolClosed))));
    }

    #[tokio::test]
    async fn liveness_probe_only_pings_stale_idle_connections() {
        let calls = Arc::new(AtomicUsize::new(0));
        let ping = || {
            let calls = Arc::clone(&calls);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                true
            }
        };
        assert!(
            liveness_probe(
                Duration::from_millis(1),
                LIVENESS_PING_IDLE_THRESHOLD,
                &ping
            )
            .await
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0, "hot path must not ping");
        assert!(
            liveness_probe(
                LIVENESS_PING_IDLE_THRESHOLD,
                LIVENESS_PING_IDLE_THRESHOLD,
                &ping
            )
            .await
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            !liveness_probe(
                LIVENESS_PING_IDLE_THRESHOLD,
                LIVENESS_PING_IDLE_THRESHOLD,
                || async { false }
            )
            .await
        );
    }

    #[test]
    fn connection_failure_logging_uses_stable_network_categories() {
        assert_eq!(
            super::mysql_connection_failure_kind(&sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "db.example.test:3306",
            ))),
            "connection_refused"
        );
        assert_eq!(
            super::mysql_connection_failure_kind(&sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "db.example.test",
            ))),
            "host_not_found"
        );
        assert_eq!(
            super::mysql_connection_failure_kind(&sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "secret endpoint",
            ))),
            "network_timeout"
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
            connect_timeout_secs: None,
            query_timeout_secs: None,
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

            let cached = explorer
                .fetch_page_with_columns(&database, &table.0, &page.columns, &request(25))
                .await
                .expect("cached-columns page should succeed");
            assert_eq!(cached.metrics.metadata_query_count, 0);
            assert_eq!(cached.metrics.metadata_ms, 0);
            assert_eq!(cached.columns, page.columns);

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
                            second_value: None,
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

    fn typed_column(name: &str, data_type: &str) -> ColumnDescription {
        ColumnDescription {
            name: name.to_owned(),
            data_type: data_type.to_owned(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }
    }

    fn indexed_typed_column(name: &str, data_type: &str) -> ColumnDescription {
        ColumnDescription {
            column_key: "MUL".to_owned(),
            ..typed_column(name, data_type)
        }
    }

    fn keyed_column(name: &str, column_key: &str) -> ColumnDescription {
        ColumnDescription {
            name: name.to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: column_key.to_owned(),
            is_auto_increment: false,
        }
    }

    fn primary_key(column: &str, value: &str) -> PrimaryKeyValue {
        PrimaryKeyValue {
            column: column.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn page_query_applies_ascending_and_default_sorts_exactly() {
        let mut ascending = request(25);
        ascending.sort = Some(TableSort {
            column: "id".to_owned(),
            direction: SortDirection::Ascending,
        });
        let plan = build_page_query("tenant", "people", &columns(), &ascending, "`id`")
            .expect("known sort column should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `people`.`id` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.effective_sort, ascending.sort);

        let mut defaulted = request(25);
        defaulted.default_sort = Some(TableSort {
            column: "display`name".to_owned(),
            direction: SortDirection::Ascending,
        });
        let plan = build_page_query("tenant", "people", &columns(), &defaulted, "`id`")
            .expect("known default-sort column should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` ORDER BY `people`.`display``name` ASC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.effective_sort, defaulted.default_sort);
    }

    #[test]
    fn page_query_rejects_unknown_filter_columns() {
        let mut unknown_filter = request(25);
        unknown_filter.filters = vec![TableFilter {
            column: "ghost".to_owned(),
            operator: FilterOperator::Equal,
            value: Some("1".to_owned()),
            second_value: None,
        }];
        assert!(matches!(
            build_page_query("tenant", "people", &columns(), &unknown_filter, "`id`"),
            Err(ConnectorError::InvalidIdentifier { kind: "column" })
        ));
    }

    #[test]
    fn page_query_compares_ordered_columns_without_casting_to_text() {
        let mut ordered = request(25);
        ordered.filters = vec![TableFilter {
            column: "id".to_owned(),
            operator: FilterOperator::GreaterOrEqual,
            value: Some("42".to_owned()),
            second_value: None,
        }];
        let plan = build_page_query("tenant", "people", &columns(), &ordered, "`id`")
            .expect("ordered filter should build");
        assert_eq!(
            plan.sql,
            "SELECT `id` FROM `tenant`.`people` WHERE `id` >= ? ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"
        );
        assert_eq!(plan.filter_values, vec!["42"]);
        assert!(!plan.sql.contains("CAST"));
    }

    #[test]
    fn backtick_quoted_identifiers_shield_semicolons_and_comment_markers() {
        for sql in [
            "SELECT * FROM `weird;table`",
            "SELECT `a--b`, `c#d`, `e/*f` FROM t;",
            "SELECT * FROM `a``b;c`",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "expected accept: {sql}"
            );
        }
    }

    #[test]
    fn string_escapes_keep_semicolons_inside_literals_and_quote_state_honest() {
        assert!(
            validate_query_statement("SELECT 'it\\'s;a' FROM t", AccessMode::ReadWrite).is_ok()
        );
        assert!(
            validate_query_statement("SELECT \"semi;colon\" FROM t", AccessMode::ReadWrite).is_ok()
        );
        for sql in [
            "SELECT \"unterminated",
            "SELECT `unterminated",
            "SELECT /* unterminated",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_err(),
                "expected reject: {sql}"
            );
        }
    }

    #[test]
    fn statements_after_a_semicolon_allow_only_comments_or_whitespace() {
        for sql in [
            "SELECT 1; -- tail",
            "SELECT 1; # tail",
            "SELECT 1; /* tail */",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "expected accept: {sql}"
            );
        }
        assert!(validate_query_statement(
            "SELECT 1; /* tail */ DELETE FROM users",
            AccessMode::ReadWrite
        )
        .is_err());
    }

    #[test]
    fn statements_without_a_recognized_read_keyword_are_rejected_on_read_only() {
        // A read-only profile only runs the read allowlist; anything else is
        // rejected before touching MySQL. A read-write profile lets the
        // server judge an unknown single statement instead.
        for sql in ["123", "SELECTX 1", "EXPLAINIFY SELECT 1"] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadOnly).is_err(),
                "expected reject: {sql}"
            );
        }
    }

    /// The comment-free text a scan produced, without the executable-comment
    /// flag the scan now also reports.
    fn scanned_text(sql: &str) -> Option<String> {
        super::scan_read_statement(sql).map(|scanned| scanned.statement)
    }

    #[test]
    fn scan_read_statement_returns_cleaned_single_statement_text() {
        assert_eq!(
            scanned_text("select 1 -- note").as_deref(),
            Some("select 1 ")
        );
        assert_eq!(scanned_text("select 1 #note").as_deref(), Some("select 1 "));
        assert_eq!(
            scanned_text("/* lead */ select 1").as_deref(),
            Some(" select 1")
        );
        assert_eq!(
            scanned_text("select /* mid */ 1").as_deref(),
            Some("select  1")
        );
        assert_eq!(
            scanned_text("select 'a''b'").as_deref(),
            Some("select 'a''b'")
        );
        assert_eq!(scanned_text("select 1;").as_deref(), Some("select 1"));
        assert_eq!(scanned_text("select 'open"), None);
        assert_eq!(scanned_text("select /* open"), None);
    }

    #[test]
    fn scan_read_statement_flags_executable_comments_only_outside_quotes() {
        for sql in [
            "/*! UPDATE t SET a = 1 */ SELECT 1",
            "/*!50000 SELECT 1 */",
            "SELECT /*!50000 INTO OUTFILE '/tmp/x' */ 1",
            "select 1 /*+ MAX_EXECUTION_TIME(1) */",
        ] {
            let scanned = super::scan_read_statement(sql).expect("scan succeeds");
            assert!(
                scanned.has_executable_comment,
                "expected an executable-comment flag: {sql}"
            );
        }
        for sql in [
            "SELECT '/*! UPDATE t SET a = 1 */'",
            "SELECT `/*! not a comment` FROM t",
            "/* ordinary note */ SELECT 1",
        ] {
            let scanned = super::scan_read_statement(sql).expect("scan succeeds");
            assert!(
                !scanned.has_executable_comment,
                "unexpected executable-comment flag: {sql}"
            );
        }
    }

    #[test]
    fn read_only_profiles_reject_executable_comments_that_the_checker_strips() {
        // The whole point: stripping `/*! ... */` leaves text that looks like a
        // plain read while MySQL still executes the hidden statement.
        let bypass = "SELECT 1 /*!50000 , (SELECT 1 FROM (UPDATE t SET a=1) x) */";
        assert_eq!(
            validate_query_statement(bypass, AccessMode::ReadOnly),
            Err(ConnectorError::InvalidQuery)
        );
        assert!(
            validate_query_statement(bypass, AccessMode::ReadWrite).is_ok(),
            "a read-write profile is allowed the same text"
        );
    }

    #[test]
    fn read_only_profiles_reject_writes_that_follow_a_with_clause() {
        for sql in [
            "WITH c AS (SELECT 1) UPDATE t SET a = 1",
            "WITH c AS (SELECT 1) DELETE FROM t",
            "WITH c AS (SELECT 1) INSERT INTO t VALUES (1)",
            "with recursive c AS (SELECT 1) update t set a = 1 where b in (select 2)",
        ] {
            assert_eq!(
                validate_query_statement(sql, AccessMode::ReadOnly),
                Err(ConnectorError::InvalidQuery),
                "expected read-only reject: {sql}"
            );
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "a read-write profile may run: {sql}"
            );
        }
    }

    #[test]
    fn read_only_profiles_reject_writes_under_explain() {
        for sql in [
            "EXPLAIN UPDATE t SET a = 1",
            "EXPLAIN ANALYZE UPDATE t SET a = 1",
            "EXPLAIN ANALYZE DELETE FROM t",
            "EXPLAIN ANALYZE INSERT INTO t VALUES (1)",
            "explain analyze replace into t values (1)",
            "EXPLAIN DROP TABLE t",
        ] {
            assert_eq!(
                validate_query_statement(sql, AccessMode::ReadOnly),
                Err(ConnectorError::InvalidQuery),
                "expected read-only reject: {sql}"
            );
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "a read-write profile may run: {sql}"
            );
        }
    }

    #[test]
    fn read_only_profiles_reject_describe_and_desc_analyze_writes() {
        // DESCRIBE/DESC are exact EXPLAIN synonyms and ANALYZE executes its
        // target, so these bypass shapes are writes despite a read first word.
        for sql in [
            "DESCRIBE ANALYZE UPDATE t SET a = 1",
            "DESC ANALYZE DELETE FROM t",
            "describe analyze update t set a = 1",
            "desc analyze delete from t",
            "EXPLAIN ANALYZE WITH cte AS (SELECT 1) UPDATE t SET a = 1",
            "DESCRIBE ANALYZE WITH cte AS (SELECT 1) DELETE FROM t",
            "EXPLAIN ANALYZE FORMAT=JSON UPDATE t SET a = 1",
        ] {
            assert_eq!(
                validate_query_statement(sql, AccessMode::ReadOnly),
                Err(ConnectorError::InvalidQuery),
                "expected read-only reject: {sql}"
            );
            assert!(
                super::query_may_write(sql),
                "expected possible write: {sql}"
            );
            assert!(
                validate_query_statement(sql, AccessMode::ReadWrite).is_ok(),
                "a read-write profile may run: {sql}"
            );
        }
    }

    #[test]
    fn read_only_profiles_keep_explain_reads_legal() {
        for sql in [
            "EXPLAIN SELECT * FROM t",
            "EXPLAIN ANALYZE SELECT * FROM t",
            "EXPLAIN FORMAT=JSON SELECT * FROM t",
            "EXPLAIN ANALYZE SELECT * FROM t WHERE note = 'update'",
            "EXPLAIN SELECT `update`, `set` FROM t",
            "DESCRIBE ANALYZE SELECT * FROM t",
            "DESC ANALYZE SELECT * FROM t",
            "DESCRIBE SELECT * FROM t",
            "DESC SELECT * FROM t",
            "EXPLAIN ANALYZE WITH cte AS (SELECT 1) SELECT * FROM cte",
            "DESCRIBE ANALYZE FORMAT=JSON SELECT * FROM t",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadOnly).is_ok(),
                "expected read-only accept: {sql}"
            );
            assert!(!super::query_may_write(sql), "expected read shape: {sql}");
        }
    }

    #[test]
    fn read_only_profiles_keep_ordinary_with_reads_legal() {
        for sql in [
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "WITH RECURSIVE c AS (SELECT 1 UNION ALL SELECT 1 FROM c) SELECT * FROM c",
            // A word that only looks like a keyword inside the CTE body.
            "WITH c AS (SELECT 'update' AS label) SELECT label FROM c",
            "WITH c AS (SELECT 1) SELECT * FROM c ORDER BY 1",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadOnly).is_ok(),
                "expected read-only accept: {sql}"
            );
        }
    }

    #[test]
    fn query_is_read_only_matches_the_read_only_policy_regardless_of_access_mode() {
        for sql in [
            "SELECT 1",
            "SELECT * FROM customers WHERE id = 42",
            "TABLE customers",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "WITH RECURSIVE c AS (SELECT 1 UNION ALL SELECT 1 FROM c) SELECT * FROM c",
            "SHOW TABLES",
            "DESCRIBE customers",
            "EXPLAIN SELECT * FROM customers",
            "EXPLAIN ANALYZE SELECT * FROM customers",
            "EXPLAIN FORMAT=JSON SELECT * FROM customers",
            "EXPLAIN ANALYZE WITH c AS (SELECT 1) SELECT * FROM c",
        ] {
            let expected = validate_query_statement(sql, AccessMode::ReadOnly).is_ok();
            assert_eq!(
                super::query_is_read_only(sql),
                expected,
                "classification must match the read-only policy: {sql}"
            );
        }
    }

    #[test]
    fn table_statement_is_a_read_for_the_explain_analyze_gate() {
        assert!(super::query_is_read_only("TABLE customers"));
        assert!(super::query_is_read_only("table customers"));
        assert!(!super::query_may_write("TABLE customers"));
        assert!(validate_query_statement("TABLE customers", AccessMode::ReadOnly).is_ok());
    }

    #[test]
    fn query_is_read_only_rejects_writes_and_unparseable_statements() {
        for sql in [
            "UPDATE customers SET name = 'x'",
            "DELETE FROM customers WHERE id = 1",
            "INSERT INTO t VALUES (1)",
            "WITH c AS (SELECT 1) UPDATE t SET x = 1",
            "EXPLAIN ANALYZE UPDATE t SET x = 1",
            "EXPLAIN ANALYZE DELETE FROM t",
            "SELECT 1; SELECT 2",
            "",
            "   ",
        ] {
            assert!(
                !super::query_is_read_only(sql),
                "DML/multi-statement/empty text is not a read-only statement: {sql}"
            );
        }
    }

    #[test]
    fn parse_explain_plan_builds_a_bounded_typed_tree() {
        let json = r#"{
            "query_block": {
                "select_id": 1,
                "cost_info": { "query_cost": "2.40" },
                "table": {
                    "table_name": "customers",
                    "access_type": "ALL",
                    "key": null,
                    "rows_produced_per_join": 137,
                    "cost_info": { "read_cost": "1.10", "prefix_cost": "2.40" },
                    "nested_loop": [
                        { "table": { "table_name": "orders", "access_type": "ref",
                                     "rows_produced_per_join": 3,
                                     "cost_info": { "query_cost": "0.50" } } }
                    ]
                }
            }
        }"#;
        let plan = super::parse_explain_plan(json, false).expect("valid JSON plan");
        assert!(!plan.truncated);
        assert!(plan.node_count >= 3);
        let root = plan.root.expect("plan has a root");
        assert_eq!(root.operation, "PLAN");
        let block = &root.children[0];
        assert_eq!(block.operation, "QUERY BLOCK");
        assert_eq!(block.estimated_cost, Some(2.4));
        let table = &block.children[0];
        assert_eq!(table.operation, "TABLE");
        assert!(table.detail.as_deref().unwrap_or("").contains("customers"));
        assert_eq!(table.estimated_rows, Some(137.0));
        assert_eq!(table.children.len(), 1);
        assert!(table.children[0].children[0]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("orders"));
    }

    #[test]
    fn parse_explain_plan_surfaces_filesort_temporary_hash_join_and_filtered() {
        // Realistic MySQL 8 `EXPLAIN FORMAT=JSON` shape: boolean
        // `using_filesort` / `using_temporary_table`, string
        // `using_join_buffer`, and string `filtered` percentages.
        fn collect(node: &super::ExplainPlanNode, out: &mut String) {
            if let Some(detail) = &node.detail {
                out.push_str(detail);
                out.push('\n');
            }
            for child in &node.children {
                collect(child, out);
            }
        }
        let json = r#"{
            "query_block": {
                "select_id": 1,
                "cost_info": { "query_cost": "1042.10" },
                "ordering_operation": {
                    "using_filesort": true,
                    "using_temporary_table": true,
                    "nested_loop": [
                        {
                            "table": {
                                "table_name": "orders",
                                "access_type": "ALL",
                                "rows": 5000,
                                "filtered": "12.00",
                                "cost_info": { "query_cost": "940.00" }
                            }
                        },
                        {
                            "using_join_buffer": "hash join",
                            "table": {
                                "table_name": "line_items",
                                "access_type": "ALL",
                                "key": null,
                                "rows": 8000,
                                "filtered": "9.50",
                                "cost_info": { "query_cost": "100.00" }
                            }
                        }
                    ]
                }
            }
        }"#;
        let plan = super::parse_explain_plan(json, false).expect("valid JSON plan");
        let mut details = String::new();
        if let Some(root) = &plan.root {
            collect(root, &mut details);
        }
        for qualifier in [
            "Using filesort",
            "Using temporary",
            "Using join buffer (hash join)",
            "filtered: 12%",
        ] {
            assert!(
                details.contains(qualifier),
                "expected {qualifier:?} in parsed details:\n{details}"
            );
        }
        assert!(details.contains("filtered: 9.5%"));
    }

    #[test]
    fn parse_explain_plan_surfaces_conditions_and_key_parts() {
        let json = r#"{
            "query_block": {
                "table": {
                    "table_name": "orders",
                    "access_type": "range",
                    "possible_keys": ["idx_customer", "idx_created"],
                    "key": "idx_customer",
                    "used_key_parts": ["customer_id", "created_at"],
                    "using_index": true,
                    "using_index_condition": true,
                    "attached_condition": "(`orders`.`customer_id` = 7)",
                    "index_condition": "(`orders`.`created_at` >= '2026-01-01')"
                }
            }
        }"#;
        let plan = super::parse_explain_plan(json, false).expect("valid JSON plan");
        let table = &plan.root.expect("root").children[0].children[0];
        let detail = table.detail.as_deref().expect("table has detail");
        let (classification, evidence) = detail.split_once('\n').expect("detail separator");
        assert!(classification.contains("orders · range · idx_customer"));
        assert!(!classification.contains("Attached condition"));
        assert!(evidence.contains("Attached condition"));
        for qualifier in [
            "Possible keys: idx_customer, idx_created",
            "Key parts: customer_id, created_at",
            "Using index",
            "Using index condition",
            "Attached condition: (`orders`.`customer_id` = 7)",
            "Index condition: (`orders`.`created_at` >= '2026-01-01')",
        ] {
            assert!(
                detail.contains(qualifier),
                "missing {qualifier:?}: {detail}"
            );
        }
    }

    #[test]
    fn parse_explain_plan_keeps_examined_and_output_estimates_distinct() {
        let fallback = r#"{
            "query_block": {
                "table": {
                    "table_name": "orders",
                    "rows_examined_per_scan": 42
                }
            }
        }"#;
        let plan = super::parse_explain_plan(fallback, false).expect("valid JSON plan");
        let table = &plan.root.expect("root").children[0].children[0];
        assert_eq!(table.estimated_rows, None);
        assert!(table
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("Estimated rows examined per scan: 42"));

        // Preserve the existing meaning and precedence when both estimates
        // are present: rows produced by the join remains the displayed value.
        let preferred = r#"{
            "query_block": {
                "table": {
                    "table_name": "orders",
                    "rows_produced_per_join": 7,
                    "rows_examined_per_scan": 42
                }
            }
        }"#;
        let plan = super::parse_explain_plan(preferred, false).expect("valid JSON plan");
        let table = &plan.root.expect("root").children[0].children[0];
        assert_eq!(table.estimated_rows, Some(7.0));
        assert!(table
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("Estimated rows examined per scan: 42"));
    }

    #[test]
    fn parse_explain_plan_bounds_optimizer_detail() {
        let condition = "x = 1 AND ".repeat(super::MAX_EXPLAIN_DETAIL_CHARS);
        let json = serde_json::json!({
            "query_block": {
                "table": {
                    "table_name": "orders",
                    "attached_condition": condition
                }
            }
        })
        .to_string();
        let plan = super::parse_explain_plan(&json, false).expect("valid JSON plan");
        let table = &plan.root.expect("root").children[0].children[0];
        assert!(table
            .detail
            .as_deref()
            .is_some_and(|detail| detail.chars().count() <= super::MAX_EXPLAIN_DETAIL_CHARS));
    }

    #[test]
    fn parse_explain_plan_marks_null_key_as_none_when_access_type_is_present() {
        let json = r#"{
            "query_block": {
                "table": {
                    "table_name": "orders",
                    "access_type": "ref",
                    "key": null,
                    "filtered": "8.50"
                }
            }
        }"#;
        let plan = super::parse_explain_plan(json, false).expect("valid JSON plan");
        let table = &plan.root.expect("root has a node").children[0].children[0];
        let detail = table.detail.as_deref().expect("table has a detail");
        assert!(detail.contains("key: none"), "detail: {detail}");
        assert!(detail.contains("orders"), "detail: {detail}");

        // Without an access type there is no access path to describe, so a
        // null key stays out of the detail.
        let no_access = r#"{"query_block":{"table":{"table_name":"orders","key":null}}}"#;
        let plan = super::parse_explain_plan(no_access, false).expect("valid JSON plan");
        let table = &plan.root.expect("root has a node").children[0].children[0];
        let detail = table.detail.as_deref().unwrap_or("");
        assert!(!detail.contains("key: none"), "detail: {detail}");
    }

    #[test]
    fn parse_explain_plan_reads_analyze_actuals_only_when_requested() {
        let json = r#"{"query_block":{"table":{"table_name":"t","actual_rows":12,"actual_time":"1.5 ms"}}}"#;
        let planned = super::parse_explain_plan(json, false).unwrap();
        let analyzed = super::parse_explain_plan(json, true).unwrap();
        let planned_table = &planned.root.unwrap().children[0].children[0];
        let analyzed_table = &analyzed.root.unwrap().children[0].children[0];
        assert_eq!(planned_table.actual_rows, None);
        assert_eq!(planned_table.actual_time_ms, None);
        assert_eq!(analyzed_table.actual_rows, Some(12));
        assert_eq!(analyzed_table.actual_time_ms, Some(1.5));
    }

    #[test]
    fn parse_explain_plan_rejects_malformed_and_truncated_json() {
        for json in ["", "{", "{\"query_block\":", "not json", "[1, 2,]"] {
            assert!(
                super::parse_explain_plan(json, false).is_err(),
                "malformed JSON must fail: {json}"
            );
        }
        // Valid JSON with no recognizable plan shape yields an empty plan.
        let empty = super::parse_explain_plan("{\"unexpected\":1}", false).unwrap();
        assert!(empty.root.is_some());
        assert_eq!(empty.node_count, 1);
    }

    #[test]
    fn parse_explain_plan_caps_pathological_node_counts() {
        // A wide plan keeps JSON nesting shallow (serde's own recursion limit
        // stays out of the way) while far exceeding our node cap.
        let tables = (0..(super::MAX_EXPLAIN_NODES + 50))
            .map(|n| format!("{{\"table\":{{\"table_name\":\"t{n}\"}}}}"))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!("{{\"query_block\":{{\"nested_loop\":[{tables}]}}}}");
        let plan = super::parse_explain_plan(&json, false).unwrap();
        assert!(plan.truncated);
        assert!(plan.node_count <= super::MAX_EXPLAIN_NODES);
    }

    #[test]
    fn read_only_profiles_reject_select_into_outfile_and_dumpfile() {
        for sql in [
            "SELECT * FROM t INTO OUTFILE '/tmp/dump.txt'",
            "SELECT * FROM t INTO DUMPFILE '/tmp/dump.bin'",
            "WITH c AS (SELECT 1) SELECT * FROM c INTO OUTFILE '/tmp/dump.txt'",
        ] {
            assert_eq!(
                validate_query_statement(sql, AccessMode::ReadOnly),
                Err(ConnectorError::InvalidQuery),
                "expected read-only reject: {sql}"
            );
        }
        // A user variable, and a column that merely contains "outfile", are not
        // server-side file writes.
        for sql in [
            "SELECT 1 INTO @scratch",
            "SELECT outfile_total FROM stats",
            "SELECT * FROM t INTO OUTFILE_TOTAL",
        ] {
            assert!(
                validate_query_statement(sql, AccessMode::ReadOnly).is_ok(),
                "expected read-only accept: {sql}"
            );
        }
    }

    #[test]
    fn mysql_date_renders_binary_payloads_verbatim() {
        assert_eq!(
            super::decode_mysql_date(&[4, 0xE8, 0x07, 12, 31]).as_deref(),
            Some("2024-12-31")
        );
        assert_eq!(
            super::decode_mysql_date(&[4, 0, 0, 0, 0]).as_deref(),
            Some("0000-00-00")
        );
        // Calendar validity is the server's job; bytes render without rollover.
        assert_eq!(
            super::decode_mysql_date(&[4, 0xE8, 0x07, 2, 30]).as_deref(),
            Some("2024-02-30")
        );
        assert_eq!(
            super::decode_mysql_date(&[4, 0x2C, 0x01, 1, 2]).as_deref(),
            Some("0300-01-02")
        );
        assert_eq!(
            super::decode_mysql_date(&[0xE8, 0x07, 12, 31]).as_deref(),
            Some("2024-12-31")
        );
        // The digit-only guard never matches dashed text dates such as
        // "2024-01-15"; only all-digit input takes the UTF-8 passthrough.
        assert_eq!(
            super::decode_mysql_date(b"2024011500").as_deref(),
            Some("2024011500")
        );
    }

    #[test]
    fn mysql_date_rejects_short_or_mismatched_payloads() {
        assert_eq!(super::decode_mysql_date(&[]), None);
        assert_eq!(super::decode_mysql_date(&[2, 0xE8, 0x07]), None);
        assert_eq!(super::decode_mysql_date(&[3, 0xE8, 0x07, 12]), None);
    }

    #[test]
    fn mysql_date_mismatched_prefix_falls_back_to_whole_value() {
        // Length byte 9 disagrees with the 2-byte total, so the whole value
        // is decoded instead; 2 bytes are too short for a date.
        assert_eq!(super::decode_mysql_date(&[9, 0xE8]), None);
        // A matching prefix that still leaves fewer than 4 payload bytes.
        assert_eq!(super::decode_mysql_date(&[1, 0xE8]), None);
    }

    #[test]
    fn mysql_date_text_protocol_dashed_date_is_returned_verbatim() {
        // The text protocol's `YYYY-MM-DD` shape must not be reinterpreted as
        // a binary payload (which used to render the garbage "12338-50-52").
        assert_eq!(
            super::decode_mysql_date(b"2024-01-15").as_deref(),
            Some("2024-01-15")
        );
        assert_eq!(
            super::decode_mysql_date(b"0000-00-00").as_deref(),
            Some("0000-00-00")
        );
    }

    #[test]
    fn temporal_text_payloads_are_copied_once_and_invalid_utf8_is_rejected() {
        assert_eq!(
            super::decode_mysql_datetime(b"2024-01-15 10:20:30.5").as_deref(),
            Some("2024-01-15 10:20:30.5")
        );
        let mut invalid = b"2024-01-15 10:20:3".to_vec();
        invalid.push(0xFF);
        assert_eq!(super::decode_mysql_datetime(&invalid), None);
    }

    #[test]
    fn mysql_datetime_renders_every_binary_length_and_preserves_micros() {
        assert_eq!(
            super::decode_mysql_datetime(b"2024-01-15 10:20:30").as_deref(),
            Some("2024-01-15 10:20:30")
        );
        assert_eq!(
            super::decode_mysql_datetime(b"2024-01-15 10:20:30.123456").as_deref(),
            Some("2024-01-15 10:20:30.123456")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[4, 0xE8, 0x07, 1, 15]).as_deref(),
            Some("2024-01-15 00:00:00")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[7, 0xE8, 0x07, 1, 15, 10, 20, 30]).as_deref(),
            Some("2024-01-15 10:20:30")
        );
        // fsp 1-2: a one-byte fractional tail (length 8).
        assert_eq!(
            super::decode_mysql_datetime(&[8, 0xE8, 0x07, 1, 15, 10, 20, 30, 45]).as_deref(),
            Some("2024-01-15 10:20:30.000045")
        );
        // fsp 3-4: a two-byte fractional tail (length 9). The fraction is
        // carried in the same string used by browse and export rendering.
        assert_eq!(
            super::decode_mysql_datetime(&[9, 0xE8, 0x07, 1, 15, 10, 20, 30, 0x39, 0x30])
                .as_deref(),
            Some("2024-01-15 10:20:30.012345")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[
                11, 0xE8, 0x07, 1, 15, 10, 20, 30, 0x40, 0xE2, 0x01, 0x00
            ])
            .as_deref(),
            Some("2024-01-15 10:20:30.123456")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[11, 0xE8, 0x07, 1, 15, 10, 20, 30, 0, 0, 0, 0])
                .as_deref(),
            Some("2024-01-15 10:20:30")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[4, 0, 0, 0, 0]).as_deref(),
            Some("0000-00-00 00:00:00")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[0xE8, 0x07, 1, 15, 10, 20, 30, 0]).as_deref(),
            Some("2024-01-15 10:20:30")
        );
    }

    #[test]
    fn mysql_datetime_rejects_truncated_payloads() {
        assert_eq!(super::decode_mysql_datetime(&[]), None);
        assert_eq!(super::decode_mysql_datetime(&[2, 0xE8, 0x07]), None);
        assert_eq!(super::decode_mysql_datetime(&[3, 0xE8, 0x07, 12]), None);
        assert_eq!(
            super::decode_mysql_datetime(&[5, 0xE8, 0x07, 1, 15, 10]),
            None
        );
    }

    #[test]
    fn mysql_datetime_mismatched_prefix_falls_back_to_whole_value() {
        // Length byte 8 disagrees with the 3-byte total, so the whole value
        // is decoded instead; 3 bytes are too short for a datetime.
        assert_eq!(super::decode_mysql_datetime(&[8, 0xE8, 0x07]), None);
    }

    #[test]
    fn mysql_datetime_text_passthrough_preserves_valid_non_ascii_utf8() {
        // The text branch validates UTF-8 but otherwise copies verbatim,
        // including non-ASCII content past the 19-byte minimum.
        let text = "2024-01-15 10:20:30é";
        assert!(text.len() >= 19);
        assert_eq!(
            super::decode_mysql_datetime(text.as_bytes()).as_deref(),
            Some(text)
        );
    }

    #[test]
    fn mysql_zero_date_renders_raw_and_genuine_null_stays_none() {
        // MySQL's zero-date wire form is a single zero length byte (F-031).
        assert_eq!(
            super::decode_mysql_date(&[0x00]).as_deref(),
            Some("0000-00-00")
        );
        assert_eq!(
            super::decode_mysql_datetime(&[0x00]).as_deref(),
            Some("0000-00-00 00:00:00")
        );
        // A genuine NULL carries no bytes; neither decoder invents a value.
        assert_eq!(super::decode_mysql_date(&[]), None);
        assert_eq!(super::decode_mysql_datetime(&[]), None);
    }

    #[test]
    fn temporal_date_and_datetime_diverge_on_shared_bytes() {
        // The borrowed-bytes change must not alias these two decoders: the
        // same payload renders differently per kind.
        let dashed = b"2024-01-15 10:20:30";
        assert_eq!(
            super::decode_mysql_datetime(dashed).as_deref(),
            Some("2024-01-15 10:20:30")
        );
        assert_eq!(
            super::decode_mysql_date(dashed).as_deref(),
            Some("12338-50-52")
        );
        let digits = b"2024011500";
        assert_eq!(
            super::decode_mysql_date(digits).as_deref(),
            Some("2024011500")
        );
        assert_eq!(
            super::decode_mysql_datetime(digits).as_deref(),
            Some("12338-50-52 48:49:49")
        );
        assert_eq!(super::decode_mysql_date(&[]), None);
        assert_eq!(super::decode_mysql_datetime(&[]), None);
    }

    #[test]
    fn mysql_datetime_fraction_survives_in_browse_and_export_text() {
        // Browse and export both render the `DateTime(String)` produced by the
        // decoder, so a dropped fraction would be visible in either surface.
        for (payload, expected) in [
            (
                &[9u8, 0xE8, 0x07, 1, 15, 10, 20, 30, 0x39, 0x30][..],
                "2024-01-15 10:20:30.012345",
            ),
            (
                &[8u8, 0xE8, 0x07, 1, 15, 10, 20, 30, 45][..],
                "2024-01-15 10:20:30.000045",
            ),
        ] {
            let rendered = super::decode_mysql_datetime(payload).expect("datetime must decode");
            assert_eq!(rendered, expected);
            assert!(rendered.contains('.'));
        }
    }

    #[test]
    fn explained_row_estimate_uses_decimal_filtered_text() {
        // A realistic EXPLAIN `filtered` DECIMAL string must scale the estimate.
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("12.00")),
            1_200
        );
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("9.50")),
            950
        );
        // Missing, malformed and non-finite values keep the old 100% fallback.
        assert_eq!(super::estimate_from_explained_rows(10_000, None), 10_000);
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("n/a")),
            10_000
        );
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("NaN")),
            10_000
        );
        // Percentages are clamped to the retained fraction's valid range.
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("150.00")),
            10_000
        );
        assert_eq!(
            super::estimate_from_explained_rows(10_000, Some("-5.00")),
            0
        );
    }

    #[test]
    fn mysql_string_literal_escapes_only_quotes() {
        // Quote doubling is valid in every SQL mode; backslashes and real
        // newlines stay literal so `NO_BACKSLASH_ESCAPES` cannot change meaning.
        assert_eq!(super::mysql_string_literal("O'Reilly"), "'O''Reilly'");
        assert_eq!(super::mysql_string_literal("a\\b\nc"), "'a\\\\b\nc'");
        assert_eq!(super::mysql_string_literal("x\\"), "'x\\\\'");
        assert_eq!(super::mysql_string_literal("plain"), "'plain'");
    }

    #[test]
    fn parse_mysql_version_reads_numeric_prefix() {
        let parse = super::parse_mysql_version;
        assert_eq!(
            parse("8.0.36"),
            Some(super::ServerVersion {
                major: 8,
                minor: 0,
                patch: 36,
            })
        );
        assert_eq!(
            parse("8.0.18-commercial"),
            Some(super::ServerVersion {
                major: 8,
                minor: 0,
                patch: 18,
            })
        );
        assert_eq!(
            parse("5.7.44-log"),
            Some(super::ServerVersion {
                major: 5,
                minor: 7,
                patch: 44,
            })
        );
        assert_eq!(
            parse("8.0"),
            Some(super::ServerVersion {
                major: 8,
                minor: 0,
                patch: 0,
            })
        );
        assert_eq!(parse(""), None);
        assert_eq!(parse("garbage"), None);
        assert_eq!(parse("8.x.1"), None);
    }

    #[test]
    fn server_version_capabilities_match_explain_minimums() {
        let v = |major, minor, patch| super::ServerVersion {
            major,
            minor,
            patch,
        };
        assert!(v(8, 0, 16).supports_explain_tree());
        assert!(!v(8, 0, 15).supports_explain_tree());
        assert!(v(8, 0, 18).supports_explain_analyze());
        assert!(v(9, 1, 0).supports_explain_analyze());
        assert!(!v(8, 0, 17).supports_explain_analyze());
        assert!(!v(5, 7, 44).supports_explain_analyze());
        assert!(!v(5, 7, 44).supports_explain_tree());
    }

    #[test]
    fn bounded_text_preview_truncates_on_multibyte_char_boundaries() {
        let (value, truncated) = bounded_text_preview(format!("{}日", "a".repeat(1_024)));
        assert!(truncated);
        assert_eq!(value.chars().count(), 1_024);
        assert_eq!(value.len(), 1_024);

        let (value, truncated) = bounded_text_preview(format!("{}日x", "a".repeat(1_023)));
        assert!(truncated);
        assert_eq!(value.chars().count(), 1_024);
        assert!(value.ends_with('日'));

        assert_eq!(bounded_text_preview(String::new()), (String::new(), false));
        assert_eq!(bounded_bytes_preview(Vec::new()), (Vec::<u8>::new(), false));
    }

    #[test]
    fn cell_value_fallbacks_map_multibyte_text_and_bound_binary_previews() {
        assert_eq!(
            super::cell_value_from_text("hello".to_owned()),
            TableCellValue::Text {
                value: "hello".to_owned(),
                truncated: false
            }
        );
        assert_eq!(
            super::cell_value_from_bytes("héllo".as_bytes().to_vec()),
            TableCellValue::Text {
                value: "héllo".to_owned(),
                truncated: false
            }
        );
        match super::cell_value_from_bytes(vec![0xFF; 1_025]) {
            TableCellValue::Bytes { value, truncated } => {
                assert_eq!(value.len(), 1_024);
                assert!(truncated);
            }
            other => panic!("expected bytes, got {other:?}"),
        }
    }

    #[test]
    fn cell_primary_key_values_require_one_to_sixteen_entries() {
        let valid: Vec<PrimaryKeyValue> = (1..=super::MAX_PRIMARY_KEY_COLUMNS)
            .map(|index| PrimaryKeyValue {
                column: format!("c{index}"),
                value: "1".to_owned(),
            })
            .collect();
        assert_eq!(super::validate_cell_primary_key_values(&valid), Ok(()));
        assert_eq!(
            super::validate_cell_primary_key_values(&[]),
            Err(ConnectorError::InvalidCellUpdate)
        );
        let too_many: Vec<PrimaryKeyValue> = (1..=(super::MAX_PRIMARY_KEY_COLUMNS + 1))
            .map(|index| PrimaryKeyValue {
                column: format!("c{index}"),
                value: "1".to_owned(),
            })
            .collect();
        assert_eq!(
            super::validate_cell_primary_key_values(&too_many),
            Err(ConnectorError::InvalidCellUpdate)
        );
    }

    #[test]
    fn cell_primary_key_values_validate_names_and_identity_size() {
        let unnamed = vec![primary_key("", "1")];
        assert!(matches!(
            super::validate_cell_primary_key_values(&unnamed),
            Err(ConnectorError::InvalidIdentifier {
                kind: "primary key column"
            })
        ));
        let oversized = vec![PrimaryKeyValue {
            column: "id".to_owned(),
            value: "x".repeat(super::MAX_CELL_UPDATE_VALUE_BYTES as usize + 1),
        }];
        assert_eq!(
            super::validate_cell_primary_key_values(&oversized),
            Err(ConnectorError::BoundExceeded {
                kind: "cell identity value",
                maximum: super::MAX_CELL_UPDATE_VALUE_BYTES,
            })
        );
    }

    #[test]
    fn cell_update_rejects_new_values_over_the_byte_bound() {
        let request = CellUpdateRequest {
            target_column: "note".to_owned(),
            primary_key_values: vec![primary_key("id", "1")],
            new_value: Some("x".repeat(super::MAX_CELL_UPDATE_VALUE_BYTES as usize + 1)),
        };
        assert_eq!(
            validate_cell_update_request(&request),
            Err(ConnectorError::BoundExceeded {
                kind: "cell update value",
                maximum: super::MAX_CELL_UPDATE_VALUE_BYTES,
            })
        );
    }

    #[test]
    fn primary_key_predicates_follow_declared_order_and_reject_mismatch() {
        let composite = vec![
            keyed_column("tenant_id", "PRI"),
            keyed_column("id", "PRI"),
            keyed_column("note", ""),
        ];
        let keys = ["tenant_id".to_owned(), "id".to_owned()];
        assert_eq!(
            super::cell_primary_key_predicates(
                &composite,
                &keys,
                &[primary_key("tenant_id", "7"), primary_key("id", "9")]
            ),
            Ok("`tenant_id` = ? AND `id` = ?".to_owned())
        );
        assert_eq!(
            super::cell_primary_key_predicates(
                &composite,
                &keys,
                &[primary_key("id", "9"), primary_key("tenant_id", "7")]
            ),
            Err(ConnectorError::InvalidCellUpdate)
        );
        assert_eq!(
            super::cell_primary_key_predicates(&composite, &keys, &[primary_key("tenant_id", "7")]),
            Err(ConnectorError::InvalidCellUpdate)
        );
        assert_eq!(
            super::cell_primary_key_predicates(&composite, &[], &[primary_key("tenant_id", "7")]),
            Err(ConnectorError::InvalidCellUpdate)
        );
    }

    #[test]
    fn primary_key_predicates_validate_metadata_before_building() {
        let composite = vec![
            keyed_column("tenant_id", "PRI"),
            keyed_column("id", "PRI"),
            keyed_column("note", ""),
        ];
        let missing_column = ["ghost".to_owned()];
        assert!(matches!(
            super::cell_primary_key_predicates(
                &composite,
                &missing_column,
                &[primary_key("ghost", "1")]
            ),
            Err(ConnectorError::InvalidIdentifier { kind: "column" })
        ));
        let non_primary = ["note".to_owned()];
        assert_eq!(
            super::cell_primary_key_predicates(
                &composite,
                &non_primary,
                &[primary_key("note", "1")]
            ),
            Err(ConnectorError::InvalidCellUpdate)
        );
        let invalid_name = ["a\0b".to_owned()];
        assert!(matches!(
            super::cell_primary_key_predicates(
                &composite,
                &invalid_name,
                &[primary_key("a\0b", "1")]
            ),
            Err(ConnectorError::InvalidIdentifier {
                kind: "primary key column"
            })
        ));
    }

    #[test]
    fn composite_cell_updates_preserve_key_order_and_support_null_writes() {
        let composite = vec![
            keyed_column("tenant_id", "PRI"),
            keyed_column("id", "PRI"),
            keyed_column("note", ""),
        ];
        let keys = ["tenant_id".to_owned(), "id".to_owned()];
        let null_write = CellUpdateRequest {
            target_column: "note".to_owned(),
            primary_key_values: vec![primary_key("tenant_id", "7"), primary_key("id", "9")],
            new_value: None,
        };
        let plan = build_cell_update_query("tenant", "people", &composite, &keys, &null_write)
            .expect("composite update should build");
        assert_eq!(
            plan.sql,
            "UPDATE `tenant`.`people` SET `note` = ? WHERE `tenant_id` = ? AND `id` = ?"
        );

        let valued_write = CellUpdateRequest {
            new_value: Some("x".to_owned()),
            ..null_write
        };
        let valued_plan =
            build_cell_update_query("tenant", "people", &composite, &keys, &valued_write)
                .expect("valued composite update should build");
        assert_eq!(valued_plan.sql, plan.sql);
    }

    #[test]
    fn composite_cell_reads_order_predicates_exactly() {
        let composite = vec![
            keyed_column("tenant_id", "PRI"),
            keyed_column("id", "PRI"),
            keyed_column("note", ""),
        ];
        let keys = ["tenant_id".to_owned(), "id".to_owned()];
        let request = CellReadRequest {
            target_column: "note".to_owned(),
            primary_key_values: vec![primary_key("tenant_id", "7"), primary_key("id", "9")],
        };
        let plan = build_cell_read_query("tenant", "people", &composite, &keys, &request)
            .expect("composite read should build");
        assert_eq!(
            plan.sql,
            "SELECT IF(COALESCE(OCTET_LENGTH(CAST(`note` AS CHAR)), 0) > 16777216, NULL, CAST(`note` AS CHAR)), COALESCE(OCTET_LENGTH(CAST(`note` AS CHAR)), 0) FROM `tenant`.`people` WHERE `tenant_id` = ? AND `id` = ? LIMIT 1"
        );
    }

    #[test]
    fn validate_identifier_enforces_byte_length_empty_and_nul_rules() {
        assert_eq!(
            super::validate_identifier("", "database"),
            Err(ConnectorError::InvalidIdentifier { kind: "database" })
        );
        assert!(super::validate_identifier(&"a".repeat(64), "table").is_ok());
        assert!(super::validate_identifier(&"a".repeat(65), "table").is_err());
        assert!(super::validate_identifier(&"é".repeat(32), "table").is_ok());
        assert!(super::validate_identifier(&"é".repeat(33), "table").is_err());
        assert!(matches!(
            super::validate_identifier("a\0b", "schema"),
            Err(ConnectorError::InvalidIdentifier { kind: "schema" })
        ));
    }

    #[test]
    fn quote_identifier_wraps_plain_and_empty_names() {
        assert_eq!(quote_identifier("orders"), "`orders`");
        assert_eq!(quote_identifier(""), "``");
    }

    #[test]
    fn bound_treats_maximum_as_inclusive_and_zero_as_invalid() {
        assert_eq!(
            validate_bound("page row limit", MAX_PAGE_ROWS, MAX_PAGE_ROWS),
            Ok(())
        );
        assert_eq!(
            validate_bound("page row limit", 0, MAX_PAGE_ROWS),
            Err(ConnectorError::BoundExceeded {
                kind: "page row limit",
                maximum: MAX_PAGE_ROWS,
            })
        );
    }

    #[test]
    fn page_filters_cap_values_by_character_count_and_offset_by_i64_range() {
        let mut request = request(25);
        request.filters = vec![TableFilter {
            column: "id".to_owned(),
            operator: FilterOperator::Contains,
            value: Some("\u{1F600}".repeat(super::MAX_FILTER_CHARACTERS)),
            second_value: None,
        }];
        assert!(validate_page_request(&request).is_ok());
        request.filters[0].value = Some("x".repeat(super::MAX_FILTER_CHARACTERS));
        assert!(validate_page_request(&request).is_ok());
        request.filters[0].value = Some("x".repeat(super::MAX_FILTER_CHARACTERS + 1));
        assert_eq!(
            validate_page_request(&request),
            Err(ConnectorError::InvalidBrowseRequest)
        );

        request.filters.clear();
        request.offset = i64::MAX as u64;
        assert!(validate_page_request(&request).is_ok());
        request.offset = i64::MAX as u64 + 1;
        assert_eq!(
            validate_page_request(&request),
            Err(ConnectorError::InvalidBrowseRequest)
        );
    }

    #[test]
    fn query_request_accepts_boundary_row_limits_and_exact_text_cap() {
        let mut boundary = query_request("SELECT 1");
        boundary.row_limit = MAX_QUERY_ROWS;
        assert!(validate_query_request(&boundary, AccessMode::ReadWrite).is_ok());

        boundary.row_limit = 25;
        boundary.sql = format!(
            "SELECT '{}'",
            "x".repeat(super::MAX_QUERY_TEXT_CHARACTERS - 9)
        );
        assert!(validate_query_request(&boundary, AccessMode::ReadWrite).is_ok());
        boundary.sql.push('x');
        assert!(validate_query_request(&boundary, AccessMode::ReadWrite).is_err());
    }

    #[test]
    fn normalize_column_name_strips_case_punctuation_and_non_ascii_bytes() {
        for (raw, expected) in [
            ("Created_At", "createdat"),
            ("createdAt", "createdat"),
            ("created-at", "createdat"),
            ("created.on", "createdon"),
            ("CREATED AT", "createdat"),
            ("créated_at", "cratedat"),
            ("ts2", "ts2"),
            ("", ""),
        ] {
            assert_eq!(super::normalize_column_name(raw), expected);
        }
    }

    #[test]
    fn heuristic_candidates_rank_before_column_order() {
        let ranked = vec![
            indexed_typed_column("ts", "datetime"),
            typed_column("updated_at", "datetime"),
            indexed_typed_column("created_at", "datetime"),
        ];
        assert_eq!(
            super::heuristic_default_sort(&ranked).map(|sort| sort.column),
            Some("created_at".to_owned())
        );

        let reversed = vec![
            typed_column("updated_at", "datetime"),
            indexed_typed_column("ts", "datetime"),
        ];
        assert_eq!(
            super::heuristic_default_sort(&reversed).map(|sort| sort.column),
            Some("ts".to_owned())
        );

        let both_styles = vec![
            indexed_typed_column("created_at", "datetime"),
            indexed_typed_column("time_created", "datetime"),
        ];
        assert_eq!(
            super::heuristic_default_sort(&both_styles).map(|sort| sort.column),
            Some("time_created".to_owned())
        );

        let event_time_first = vec![
            indexed_typed_column("created_at", "datetime"),
            indexed_typed_column("eventTime", "datetime"),
        ];
        assert_eq!(
            super::heuristic_default_sort(&event_time_first).map(|sort| sort.column),
            Some("eventTime".to_owned())
        );

        let only_updated = vec![typed_column("updated_at", "datetime")];
        assert_eq!(super::heuristic_default_sort(&only_updated), None);
    }

    #[test]
    fn mysql_column_kind_classifies_the_full_type_vocabulary() {
        let cases = [
            ("tinyint(1)", super::ColumnKind::Boolean),
            ("tinyint(1) unsigned", super::ColumnKind::Boolean),
            ("tinyint(4)", super::ColumnKind::SignedInteger),
            ("smallint unsigned", super::ColumnKind::UnsignedInteger),
            ("mediumint", super::ColumnKind::SignedInteger),
            ("integer unsigned", super::ColumnKind::UnsignedInteger),
            ("bigint(20) unsigned", super::ColumnKind::UnsignedInteger),
            ("decimal(18,6)", super::ColumnKind::Decimal),
            ("numeric", super::ColumnKind::Decimal),
            ("float", super::ColumnKind::FloatingPoint),
            ("double unsigned", super::ColumnKind::FloatingPoint),
            ("real", super::ColumnKind::FloatingPoint),
            ("date", super::ColumnKind::Date),
            ("timestamp(6)", super::ColumnKind::DateTime),
            ("time(3)", super::ColumnKind::Time),
            ("bit(8)", super::ColumnKind::UnsignedInteger),
            ("geometry", super::ColumnKind::Bytes),
            ("point", super::ColumnKind::Bytes),
            ("linestring", super::ColumnKind::Bytes),
            ("polygon", super::ColumnKind::Bytes),
            ("multipoint", super::ColumnKind::Bytes),
            ("multilinestring", super::ColumnKind::Bytes),
            ("multipolygon", super::ColumnKind::Bytes),
            ("geometrycollection", super::ColumnKind::Bytes),
            ("enum('context','other')", super::ColumnKind::Text),
            ("set('a','b')", super::ColumnKind::Text),
            (" json ", super::ColumnKind::Json),
            ("mystery_type", super::ColumnKind::Text),
        ];
        for (data_type, expected) in cases {
            assert_eq!(
                mysql_column_kind(data_type),
                expected,
                "kind for {data_type}"
            );
        }
    }

    #[test]
    fn bounded_previews_target_large_text_geometry_but_not_enum_set_or_sized_strings() {
        for data_type in [
            "json",
            "tinytext",
            "text",
            "mediumtext",
            "longtext",
            "tinyblob",
            "blob",
            "mediumblob",
            "longblob",
            "geometry",
            "point",
            "linestring",
            "polygon",
            "multipoint",
            "multilinestring",
            "multipolygon",
            "geometrycollection",
            "varchar(2000)",
            "char(2000)",
            "varbinary(4096)",
            "binary(1025)",
            "varchar",
            "varchar(abc)",
            "varchar()",
        ] {
            let column = typed_column("c", data_type);
            assert!(
                super::needs_bounded_preview(&column),
                "{data_type} should bound its preview"
            );
        }
        for data_type in [
            "enum('context','other')",
            "set('a','b')",
            "char(36)",
            "varchar(1024)",
            "binary(16)",
            "varbinary(255)",
            "char(1024)",
            "bigint unsigned",
            "decimal(18,6)",
            "datetime(6)",
        ] {
            let column = typed_column("c", data_type);
            assert!(
                !super::needs_bounded_preview(&column),
                "{data_type} should project natively"
            );
        }

        assert_eq!(
            projection_for_column(&typed_column("status", "enum('context','other')")),
            "`status`"
        );
        assert_eq!(
            projection_for_column(&typed_column("memo", "varchar(2000)")),
            "LEFT(`memo`, 1025) AS `memo`"
        );
        assert_eq!(
            preview_projections(&[
                typed_column("id", "bigint"),
                typed_column("payload", "json")
            ]),
            "`id`, LEFT(`payload`, 1025) AS `payload`"
        );
    }

    #[test]
    fn index_grouping_detects_primary_case_insensitively_and_interleaves_groups() {
        let indexes = group_index_rows(vec![
            (
                "idx_a".to_owned(),
                "col_a".to_owned(),
                1,
                "HASH".to_owned(),
                1,
                None,
            ),
            (
                "PRIMARY".to_owned(),
                "id".to_owned(),
                0,
                "BTREE".to_owned(),
                1,
                Some(3),
            ),
            (
                "idx_a".to_owned(),
                "col_b".to_owned(),
                1,
                "HASH".to_owned(),
                2,
                Some(5),
            ),
            (
                "primary".to_owned(),
                "x".to_owned(),
                0,
                "BTREE".to_owned(),
                1,
                Some(8),
            ),
        ]);
        assert_eq!(indexes.len(), 3);
        assert_eq!(indexes[0].name, "idx_a");
        assert_eq!(indexes[0].columns, ["col_a", "col_b"]);
        assert!(!indexes[0].is_unique);
        assert!(!indexes[0].is_primary);
        assert_eq!(indexes[0].index_type, "HASH");
        assert_eq!(indexes[0].cardinality, Some(5));
        assert_eq!(indexes[1].name, "PRIMARY");
        assert_eq!(indexes[1].cardinality, Some(3));
        assert!(indexes[1].is_primary);
        assert!(indexes[1].is_unique);
        assert!(indexes[2].is_primary, "lowercase primary is still detected");
        assert_eq!(indexes[2].name, "primary");
        assert_eq!(indexes[2].cardinality, Some(8));
        assert!(group_index_rows(Vec::new()).is_empty());
    }

    #[test]
    fn stats_rows_map_every_field_and_missing_rows_stay_all_none() {
        let full = super::table_stats_from_row(Some((
            Some("InnoDB".to_owned()),
            Some("utf8mb4_0900_ai_ci".to_owned()),
            Some("tenant notes".to_owned()),
            Some(12),
            Some(16_384),
            Some(4_096),
            Some(0),
            Some(128),
            Some("Dynamic".to_owned()),
            Some(13),
            Some("2026-01-02 03:04:05".to_owned()),
            None,
            Some("utf8mb4".to_owned()),
        )));
        assert_eq!(
            full,
            super::TableStats {
                engine: Some("InnoDB".to_owned()),
                collation: Some("utf8mb4_0900_ai_ci".to_owned()),
                comment: Some("tenant notes".to_owned()),
                estimated_rows: Some(12),
                data_length: Some(16_384),
                index_length: Some(4_096),
                created_at: Some("2026-01-02 03:04:05".to_owned()),
                updated_at: None,
                data_free: Some(0),
                avg_row_length: Some(128),
                row_format: Some("Dynamic".to_owned()),
                auto_increment_next: Some(13),
                charset: Some("utf8mb4".to_owned()),
            }
        );

        let sparse = super::table_stats_from_row(Some((
            Some("MEMORY".to_owned()),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )));
        assert_eq!(sparse.engine.as_deref(), Some("MEMORY"));
        assert_eq!(sparse.charset, None, "a NULL collation yields no charset");
        assert_eq!(sparse.auto_increment_next, None);
        assert_eq!(sparse.row_format, None);

        assert_eq!(
            super::table_stats_from_row(None),
            super::TableStats {
                engine: None,
                collation: None,
                comment: None,
                estimated_rows: None,
                data_length: None,
                index_length: None,
                created_at: None,
                updated_at: None,
                data_free: None,
                avg_row_length: None,
                row_format: None,
                auto_increment_next: None,
                charset: None,
            },
            "a missing statistics row maps to an all-unreported snapshot"
        );
    }

    #[test]
    fn tls_modes_map_one_to_one_onto_sqlx_settings() {
        assert!(matches!(
            super::to_sqlx_tls_mode(TlsMode::Disabled),
            sqlx::mysql::MySqlSslMode::Disabled
        ));
        assert!(matches!(
            super::to_sqlx_tls_mode(TlsMode::Preferred),
            sqlx::mysql::MySqlSslMode::Preferred
        ));
        assert!(matches!(
            super::to_sqlx_tls_mode(TlsMode::Required),
            sqlx::mysql::MySqlSslMode::Required
        ));
    }

    fn auto_pk_columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint unsigned".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "label".to_owned(),
                data_type: "varchar(64)".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    fn plain_browse(page_size: u32) -> TableBrowseRequest {
        TableBrowseRequest {
            offset: 0,
            page_size,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    #[test]
    fn keyset_first_page_sql_is_identical_to_offset_first_page_sql() {
        let columns = auto_pk_columns();
        let request = plain_browse(25);
        let projection = preview_projections(&columns);
        let offset = build_page_query("tenant", "people", &columns, &request, &projection)
            .expect("offset plan builds");
        let keyset =
            build_keyset_page_query("tenant", "people", &columns, &request, &projection, None)
                .expect("keyset plan builds")
                .expect("auto-increment PK default is keyset eligible");
        assert_eq!(keyset.sql, offset.sql);
        assert_eq!(keyset.effective_sort, offset.effective_sort);
        assert!(keyset.cursor_values.is_empty());
        assert!(keyset
            .sql
            .contains("ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"));
    }

    #[test]
    fn keyset_later_pages_add_only_an_exclusive_key_predicate() {
        let columns = auto_pk_columns();
        let request = plain_browse(25);
        let projection = preview_projections(&columns);
        let cursor = [PrimaryKeyValue {
            column: "id".to_owned(),
            value: "42".to_owned(),
        }];
        let plan = build_keyset_page_query(
            "tenant",
            "people",
            &columns,
            &request,
            &projection,
            Some(&cursor),
        )
        .expect("keyset plan builds")
        .expect("keyset eligible");
        assert!(plan
            .sql
            .contains("WHERE `people`.`id` < ? ORDER BY `people`.`id` DESC"));
        assert!(plan
            .sql
            .contains("ORDER BY `people`.`id` DESC LIMIT ? OFFSET ?"));
        assert_eq!(plan.cursor_values, ["42"]);
    }

    #[test]
    fn keyset_ascending_unique_default_sort_uses_greater_than() {
        let columns = vec![
            ColumnDescription {
                name: "email".to_owned(),
                data_type: "varchar(128)".to_owned(),
                nullable: false,
                column_key: "UNI".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "int".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let mut request = plain_browse(25);
        request.default_sort = Some(TableSort {
            column: "email".to_owned(),
            direction: SortDirection::Ascending,
        });
        let projection = preview_projections(&columns);
        let cursor = [PrimaryKeyValue {
            column: "email".to_owned(),
            value: "beta@example.test".to_owned(),
        }];
        let plan = build_keyset_page_query(
            "tenant",
            "people",
            &columns,
            &request,
            &projection,
            Some(&cursor),
        )
        .expect("keyset plan builds")
        .expect("non-null unique default sort is eligible");
        assert!(plan
            .sql
            .contains("WHERE `people`.`email` > ? ORDER BY `people`.`email` ASC"));
        assert_eq!(plan.cursor_values, ["beta@example.test"]);
    }

    #[test]
    fn keyset_falls_back_to_offset_for_custom_sort_keyless_and_uncomparable_keys() {
        let columns = auto_pk_columns();
        let mut custom = plain_browse(25);
        custom.sort = Some(TableSort {
            column: "label".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert!(keyset_browse_key(&columns, &custom).is_none());

        let keyless = vec![ColumnDescription {
            name: "label".to_owned(),
            data_type: "varchar(64)".to_owned(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }];
        assert!(keyset_browse_key(&keyless, &plain_browse(25)).is_none());

        let composite = vec![
            ColumnDescription {
                name: "tenant".to_owned(),
                data_type: "int".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "int".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: false,
            },
        ];
        assert!(keyset_browse_key(&composite, &plain_browse(25)).is_none());

        let nullable_unique = vec![ColumnDescription {
            name: "code".to_owned(),
            data_type: "varchar(32)".to_owned(),
            nullable: true,
            column_key: "UNI".to_owned(),
            is_auto_increment: false,
        }];
        let mut request = plain_browse(25);
        request.default_sort = Some(TableSort {
            column: "code".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert!(keyset_browse_key(&nullable_unique, &request).is_none());

        let binary_key = vec![ColumnDescription {
            name: "token".to_owned(),
            data_type: "varbinary(64)".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: false,
        }];
        let mut binary_request = plain_browse(25);
        binary_request.default_sort = Some(TableSort {
            column: "token".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert!(keyset_browse_key(&binary_key, &binary_request).is_none());

        let long_key = vec![ColumnDescription {
            name: "body".to_owned(),
            data_type: "text".to_owned(),
            nullable: false,
            column_key: "UNI".to_owned(),
            is_auto_increment: false,
        }];
        let mut long_request = plain_browse(25);
        long_request.default_sort = Some(TableSort {
            column: "body".to_owned(),
            direction: SortDirection::Ascending,
        });
        assert!(keyset_browse_key(&long_key, &long_request).is_none());
    }

    #[test]
    fn keyset_explicit_page_jump_falls_back_to_offset() {
        let columns = auto_pk_columns();
        let mut request = plain_browse(25);
        request.offset = 75;
        let projection = preview_projections(&columns);
        let plan =
            build_keyset_page_query("tenant", "people", &columns, &request, &projection, None)
                .expect("no cursor for a page jump is valid");
        assert!(plan.is_none());
    }

    #[test]
    fn keyset_rejects_a_cursor_for_the_wrong_key_column() {
        let columns = auto_pk_columns();
        let request = plain_browse(25);
        let cursor = [PrimaryKeyValue {
            column: "label".to_owned(),
            value: "x".to_owned(),
        }];
        assert_eq!(
            build_keyset_page_query(
                "tenant",
                "people",
                &columns,
                &request,
                &preview_projections(&columns),
                Some(&cursor),
            )
            .err(),
            Some(ConnectorError::InvalidBrowseRequest)
        );
        let eligible = keyset_browse_key(&columns, &request).expect("eligible");
        assert_eq!(eligible.projection_index, 0);
        assert_eq!(eligible.column_name, "id");
        assert_eq!(eligible.direction, SortDirection::Descending);
    }

    fn live_config() -> ConnectionConfig {
        let env_or = |name: &str, fallback: &str| {
            std::env::var(name).unwrap_or_else(|_| fallback.to_owned())
        };
        let port = std::env::var("MYSQL_TEST_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(13_306);
        ConnectionConfig {
            host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
            port,
            username: env_or("MYSQL_TEST_USERNAME", "root"),
            password: env_or("MYSQL_TEST_PASSWORD", "mydbms-test"),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Disabled,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        }
    }

    #[tokio::test]
    #[ignore = "live MySQL pool saturation; run via make test-integration"]
    async fn saturated_pool_keeps_its_connections_and_reports_only_a_timeout() {
        use super::MAX_POOL_CONNECTIONS;

        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let mut held = Vec::new();
        for _ in 0..MAX_POOL_CONNECTIONS {
            held.push(
                explorer
                    .pool_for_test()
                    .acquire()
                    .await
                    .expect("hold every pooled connection"),
            );
        }
        assert_eq!(explorer.open_connection_count(), MAX_POOL_CONNECTIONS);
        let request = TableBrowseRequest {
            offset: 0,
            page_size: super::ALLOWED_PAGE_ROWS[0],
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        };
        let error = explorer
            .fetch_page("mydbms_it", "types_kitchen", &request)
            .await
            .expect_err("a fully checked-out pool times out on acquire");
        assert_eq!(
            error,
            ConnectorError::OperationTimedOut {
                operation: "acquire connection"
            }
        );
        assert_eq!(
            explorer.open_connection_count(),
            MAX_POOL_CONNECTIONS,
            "a saturated but healthy pool must not be rebuilt"
        );
        drop(held);
    }

    #[tokio::test]
    #[ignore = "live MySQL idle liveness; run via make test-integration"]
    async fn killed_idle_connection_is_replaced_without_a_query_error() {
        use sqlx::Connection as _;

        let config = live_config();
        // Threshold zero forces the real before_acquire ping on every acquire;
        // production always uses the 30s threshold.
        let explorer = MySqlExplorer::connect_with_liveness_threshold(
            &config,
            Arc::new(super::DiagnosticsRecorder::new()),
            Duration::ZERO,
        )
        .await
        .expect("integration database should connect");
        explorer
            .execute_query(
                "mydbms_it",
                &super::QueryRequest {
                    sql: "SELECT 1".to_owned(),
                    row_limit: 1,
                },
            )
            .await
            .expect("warm the pooled connection");
        let id = explorer
            .last_query_connection_id()
            .expect("the warm query captured its server connection id");
        let options = super::mysql_connect_options(&config);
        let mut killer = sqlx::mysql::MySqlConnection::connect_with(&options)
            .await
            .expect("separate killer connection opens");
        sqlx::raw_sql(&format!("KILL {id}"))
            .execute(&mut killer)
            .await
            .expect("server kills the idle pooled connection");
        let page = explorer
            .execute_query(
                "mydbms_it",
                &super::QueryRequest {
                    sql: "SELECT 1".to_owned(),
                    row_limit: 1,
                },
            )
            .await
            .expect("the dead connection is replaced silently by before_acquire");
        assert_eq!(page.rows.len(), 1);
    }

    #[tokio::test]
    #[ignore = "live MySQL fixture parity; run via make test-integration"]
    async fn keyset_browse_matches_offset_over_seeded_fixtures() {
        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let columns = explorer
            .describe_table("mydbms_it", "wide_rows")
            .await
            .expect("describe wide_rows");

        let mut cursor: Option<Vec<PrimaryKeyValue>> = None;
        let mut offset = 0u64;
        loop {
            let mut offset_request = plain_browse(25);
            offset_request.offset = offset;
            let offset_page = explorer
                .fetch_page_with_columns("mydbms_it", "wide_rows", &columns, &offset_request)
                .await
                .expect("offset page");

            let keyset_request = plain_browse(25);
            let keyset_page = explorer
                .fetch_keyset_page_with_columns(
                    "mydbms_it",
                    "wide_rows",
                    &columns,
                    &keyset_request,
                    cursor.as_deref(),
                )
                .await
                .expect("keyset page");
            assert_eq!(keyset_page.page.rows, offset_page.rows);
            assert_eq!(keyset_page.page.has_more, offset_page.has_more);
            assert_eq!(keyset_page.page.effective_sort, offset_page.effective_sort);
            assert_eq!(keyset_page.next_primary_key.is_some(), offset_page.has_more);

            if !offset_page.has_more {
                break;
            }
            offset += 25;
            cursor = keyset_page.next_primary_key;
        }
        assert_eq!(
            offset, 50,
            "60 seeded rows -> 25 + 25 + 10, last page partial"
        );
    }

    #[tokio::test]
    #[ignore = "live MySQL fixture parity; run via make test-integration"]
    async fn keyset_fallbacks_match_offset_over_seeded_fixtures() {
        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");

        let mut custom_sort = plain_browse(25);
        custom_sort.sort = Some(TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Ascending,
        });
        let mut page_jump = plain_browse(25);
        page_jump.offset = 30;
        let cases = [
            ("wide_rows", custom_sort),
            ("no_pk", plain_browse(25)),
            ("wide_rows", page_jump),
        ];
        for (table, request) in cases {
            let columns = explorer
                .describe_table("mydbms_it", table)
                .await
                .expect("describe table");
            let offset_page = explorer
                .fetch_page_with_columns("mydbms_it", table, &columns, &request)
                .await
                .expect("offset page");
            let keyset_page = explorer
                .fetch_keyset_page_with_columns("mydbms_it", table, &columns, &request, None)
                .await
                .expect("keyset page");
            assert_eq!(keyset_page.page.rows, offset_page.rows, "table {table}");
            assert_eq!(
                keyset_page.page.has_more, offset_page.has_more,
                "table {table}"
            );
            assert!(keyset_page.next_primary_key.is_none(), "table {table}");
        }
    }

    struct GuardedFixture {
        explorer: MySqlExplorer,
        columns: Vec<ColumnDescription>,
        primary_keys: Vec<String>,
        read_request: CellReadRequest,
        request: CellUpdateRequest,
        restore: CellUpdateRequest,
    }

    async fn guarded_fixture() -> GuardedFixture {
        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let columns = explorer
            .describe_table("mydbms_it", "composite_pk")
            .await
            .expect("describe fixture table");
        let primary_keys = explorer
            .describe_primary_key("mydbms_it", "composite_pk")
            .await
            .expect("describe fixture primary key");
        // The one fixture row no other live write test mutates; its note is
        // NULL, so restore keeps the row exactly as seeded.
        let keys = vec![
            primary_key("tenant_id", "1"),
            primary_key("external_id", "beta"),
        ];
        let read_request = CellReadRequest {
            target_column: "note".to_owned(),
            primary_key_values: keys.clone(),
        };
        let before = read_guarded_value(&explorer, &columns, &primary_keys, &read_request)
            .await
            .expect("read fixture row");
        let request = CellUpdateRequest {
            target_column: "note".to_owned(),
            primary_key_values: keys,
            new_value: Some("guarded-write".to_owned()),
        };
        let restore = CellUpdateRequest {
            new_value: before,
            ..request.clone()
        };
        GuardedFixture {
            explorer,
            columns,
            primary_keys,
            read_request,
            request,
            restore,
        }
    }

    async fn read_guarded_value(
        explorer: &MySqlExplorer,
        columns: &[ColumnDescription],
        primary_keys: &[String],
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        explorer
            .read_cell_with_columns("mydbms_it", "composite_pk", columns, primary_keys, request)
            .await
    }

    async fn read_guarded_note(fixture: &GuardedFixture) -> Result<Option<String>, ConnectorError> {
        read_guarded_value(
            &fixture.explorer,
            &fixture.columns,
            &fixture.primary_keys,
            &fixture.read_request,
        )
        .await
    }

    async fn assert_matching_guard_writes(fixture: &GuardedFixture, before: Option<&str>) {
        assert_eq!(
            fixture
                .explorer
                .update_cell_guarded_with_columns(
                    "mydbms_it",
                    "composite_pk",
                    &fixture.columns,
                    &fixture.primary_keys,
                    &fixture.request,
                    before,
                    false,
                )
                .await
                .expect("matching guard"),
            super::GuardedCellUpdateOutcome::Written
        );
        assert_eq!(
            read_guarded_note(fixture).await.expect("reread"),
            Some("guarded-write".to_owned())
        );
        fixture
            .explorer
            .update_cell_with_columns(
                "mydbms_it",
                "composite_pk",
                &fixture.columns,
                &fixture.primary_keys,
                &fixture.restore,
            )
            .await
            .expect("restore fixture");
    }

    async fn assert_stale_guard_conflicts(fixture: &GuardedFixture, before: Option<&str>) {
        let stale = fixture
            .explorer
            .update_cell_guarded_with_columns(
                "mydbms_it",
                "composite_pk",
                &fixture.columns,
                &fixture.primary_keys,
                &fixture.request,
                Some("definitely stale"),
                false,
            )
            .await
            .expect("conflicting guard");
        assert_eq!(
            stale,
            super::GuardedCellUpdateOutcome::Conflict {
                loaded: Some("definitely stale".to_owned()),
                server: before.map(str::to_owned),
                mine: Some("guarded-write".to_owned()),
            }
        );
        assert_eq!(
            read_guarded_note(fixture)
                .await
                .expect("no write on conflict"),
            before.map(str::to_owned)
        );
    }

    async fn assert_explicit_overwrite_writes(fixture: &GuardedFixture) {
        assert_eq!(
            fixture
                .explorer
                .update_cell_guarded_with_columns(
                    "mydbms_it",
                    "composite_pk",
                    &fixture.columns,
                    &fixture.primary_keys,
                    &fixture.request,
                    Some("definitely stale"),
                    true,
                )
                .await
                .expect("explicit overwrite"),
            super::GuardedCellUpdateOutcome::Written
        );
        assert_eq!(
            read_guarded_note(fixture).await.expect("overwrote"),
            Some("guarded-write".to_owned())
        );
        fixture
            .explorer
            .update_cell_with_columns(
                "mydbms_it",
                "composite_pk",
                &fixture.columns,
                &fixture.primary_keys,
                &fixture.restore,
            )
            .await
            .expect("restore fixture after overwrite");
    }

    #[tokio::test]
    #[ignore = "live MySQL BLOB guard; run via make test-integration"]
    async fn guarded_cell_update_conflicts_when_a_blob_changes_after_load() {
        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let columns = explorer
            .describe_table("mydbms_it", "types_kitchen")
            .await
            .expect("describe fixture table");
        let primary_keys = explorer
            .describe_primary_key("mydbms_it", "types_kitchen")
            .await
            .expect("describe fixture primary key");
        let key = primary_key("id", "1");
        let read_request = CellReadRequest {
            target_column: "blob_data".to_owned(),
            primary_key_values: vec![key.clone()],
        };
        let loaded = explorer
            .read_cell_with_columns(
                "mydbms_it",
                "types_kitchen",
                &columns,
                &primary_keys,
                &read_request,
            )
            .await
            .expect("read fixture blob");
        assert!(
            decode_hex_cell(loaded.as_deref()).is_some(),
            "binary cells must be readable as hex"
        );
        explorer
            .execute_query(
                "mydbms_it",
                &super::QueryRequest {
                    sql: "UPDATE mydbms_it.types_kitchen SET blob_data = X'CAFEBABE' WHERE id = 1"
                        .to_owned(),
                    row_limit: 1,
                },
            )
            .await
            .expect("mutate blob behind the loaded snapshot");

        let outcome = explorer
            .update_cell_guarded_with_columns(
                "mydbms_it",
                "types_kitchen",
                &columns,
                &primary_keys,
                &super::CellUpdateRequest {
                    target_column: "blob_data".to_owned(),
                    primary_key_values: vec![key],
                    new_value: Some("0xFEED".to_owned()),
                },
                loaded.as_deref(),
                false,
            )
            .await
            .expect("guard reports the binary conflict");
        assert_eq!(
            outcome,
            super::GuardedCellUpdateOutcome::Conflict {
                loaded,
                server: Some("0xcafebabe".to_owned()),
                mine: Some("0xFEED".to_owned()),
            }
        );
        explorer
            .execute_query(
                "mydbms_it",
                &super::QueryRequest {
                    sql: "UPDATE mydbms_it.types_kitchen SET blob_data = X'DEADBEEF' WHERE id = 1"
                        .to_owned(),
                    row_limit: 1,
                },
            )
            .await
            .expect("restore blob fixture");
    }

    #[tokio::test]
    #[ignore = "live MySQL write-conflict guard; run via make test-integration"]
    async fn guarded_cell_update_writes_only_for_the_loaded_value() {
        let fixture = guarded_fixture().await;
        let before = read_guarded_note(&fixture).await.expect("read fixture row");
        assert_matching_guard_writes(&fixture, before.as_deref()).await;
        assert_stale_guard_conflicts(&fixture, before.as_deref()).await;
        assert_explicit_overwrite_writes(&fixture).await;
    }

    async fn snapshot_fixture_table(explorer: &MySqlExplorer, table: &str) -> &'static str {
        let database = "mydbms_export_fixture";
        let mut connection = explorer
            .pool_for_test()
            .acquire()
            .await
            .expect("acquire fixture connection");
        let _ = sqlx::query(&format!("DROP TABLE IF EXISTS `{database}`.`{table}`"))
            .execute(&mut *connection)
            .await;
        sqlx::query(&format!(
            "CREATE TABLE `{database}`.`{table}` (id INT NOT NULL) ENGINE=InnoDB"
        ))
        .execute(&mut *connection)
        .await
        .expect("create snapshot fixture");
        database
    }

    fn snapshot_id_column() -> Vec<ColumnDescription> {
        vec![ColumnDescription {
            name: "id".to_owned(),
            data_type: "int".to_owned(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }]
    }

    #[tokio::test]
    #[ignore = "live MySQL export snapshot; run via make test-integration"]
    async fn export_snapshot_offset_pages_skip_no_rows_when_inserts_race() {
        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let table = format!("mydbms_snapshot_export_{}", std::process::id());
        let database = snapshot_fixture_table(&explorer, &table).await;
        let mut connection = explorer
            .pool_for_test()
            .acquire()
            .await
            .expect("acquire seed connection");
        for id in 0..50 {
            sqlx::query(&format!("INSERT INTO `{database}`.`{table}` VALUES ({id})"))
                .execute(&mut *connection)
                .await
                .expect("seed snapshot fixture");
        }
        drop(connection);

        let columns = snapshot_id_column();
        let mut session = explorer
            .begin_export_snapshot()
            .await
            .expect("snapshot should start")
            .expect("InnoDB fixture should provide a snapshot");
        {
            let mut writer = explorer
                .pool_for_test()
                .acquire()
                .await
                .expect("acquire concurrent writer");
            for id in 50..70 {
                sqlx::query(&format!("INSERT INTO `{database}`.`{table}` VALUES ({id})"))
                    .execute(&mut *writer)
                    .await
                    .expect("insert during export");
            }
        }

        let mut seen = Vec::new();
        let mut offset = 0u64;
        loop {
            let request = TableExportRequest {
                after_primary_key: None,
                offset,
                page_size: ALLOWED_EXPORT_ROWS[0],
            };
            let page = explorer
                .fetch_export_page_in_snapshot(
                    &mut session,
                    database,
                    &table,
                    &columns,
                    &[],
                    &request,
                )
                .await
                .expect("read pinned export page");
            for row in &page.rows {
                let TableCellValue::SignedInteger(id) = row[0] else {
                    panic!("snapshot fixture id should decode as a signed integer");
                };
                seen.push(id);
            }
            if !page.has_more {
                break;
            }
            offset += page.rows.len() as u64;
        }
        drop(session);
        seen.sort_unstable();
        assert_eq!(seen, (0..50).collect::<Vec<i64>>());

        let mut connection = explorer
            .pool_for_test()
            .acquire()
            .await
            .expect("acquire cleanup connection");
        let _ = sqlx::query(&format!("DROP TABLE `{database}`.`{table}`"))
            .execute(&mut *connection)
            .await;
    }

    #[tokio::test]
    #[ignore = "live MySQL export snapshot; run via make test-integration"]
    async fn dropping_export_snapshot_releases_its_connection_to_the_pool() {
        use super::MAX_POOL_CONNECTIONS;

        let explorer = MySqlExplorer::connect(&live_config())
            .await
            .expect("integration database should connect");
        let mut held = Vec::new();
        for _ in 0..MAX_POOL_CONNECTIONS - 1 {
            held.push(
                explorer
                    .pool_for_test()
                    .acquire()
                    .await
                    .expect("hold all but one pooled connection"),
            );
        }
        let session = explorer
            .begin_export_snapshot()
            .await
            .expect("snapshot should start")
            .expect("snapshot should use the last pooled connection");
        drop(session);

        let mut released = tokio::time::timeout(Duration::from_secs(3), async {
            explorer
                .pool_for_test()
                .acquire()
                .await
                .expect("dropped session must return its connection")
        })
        .await
        .expect("snapshot cleanup must not block pool reuse");
        // MySQL has no `@@in_transaction`; ask the performance schema whether
        // that exact physical connection still has an open transaction.
        let active_transactions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM performance_schema.events_transactions_current \
             WHERE THREAD_ID = PS_CURRENT_THREAD_ID() AND STATE = 'ACTIVE'",
        )
        .fetch_one(&mut *released)
        .await
        .expect("read transaction state");
        assert_eq!(
            active_transactions, 0,
            "snapshot transaction must be rolled back"
        );
    }
}
