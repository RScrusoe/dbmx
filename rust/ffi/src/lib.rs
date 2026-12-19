//! Narrow, generated Rust-to-Swift boundary.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Once,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use my_dbms_connectors::d1 as d1_connector;
use my_dbms_connectors::{
    completion::{self, CompletionKind, ReferencedTableColumns},
    d1::{d1_search_path, d1_working_dir, locate_wrangler, D1Explorer},
    diagnostics::{
        DiagnosticCacheState as ConnectorDiagnosticCacheState,
        DiagnosticDetails as ConnectorDiagnosticDetails,
        DiagnosticEvent as ConnectorDiagnosticEvent,
        DiagnosticOutcome as ConnectorDiagnosticOutcome,
        DiagnosticSnapshot as ConnectorDiagnosticSnapshot,
        DiagnosticStats as ConnectorDiagnosticStats, DiagnosticsRecorder,
    },
    foreign_key_target as connector_foreign_key_target, preview_cell_update_sql,
    preview_row_delete_sql, render_page_sql, ColumnDescription, ConnectorError, DatabaseExplorer,
    ForeignKeyDescription, KeysetBrowsePage, MySqlExplorer, TableCellValue, TableIndexDescription,
    TableOverview, TablePage, TableStats, MAX_LIST_RESULTS, MAX_QUERY_CONTINUATION_ROWS,
};
use my_dbms_domain::{
    AccessMode, CellReadRequest, CellUpdateRequest, ConnectionConfig, ConnectionEngine,
    FilterOperator, PrimaryKeyValue, QueryRequest, RowDeleteRequest, SortDirection,
    TableBrowseRequest, TableExportRequest, TableFilter, TableSort, TlsMode,
};
use my_dbms_persistence::{
    CachedColumn, CachedDatabaseCatalog, CachedTableCatalog, CachedTableIndex, CachedTableSchema,
    CachedTableStats, CleartextCredential, ConnectionProfile, ConnectionProfileId,
    CredentialProfileId, PersistentStore, RecentQuickConnect, RecentVisitedTable, SettingKey,
    SettingValue, TableBrowsePreference, UsageEvent, UsageEventKind,
};
use profile_explorer::ProfileExplorer;
use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    layer::{Layer, SubscriberExt},
};

pub mod cross_tenant_compare;
pub mod data_quality;
mod explain;
mod foreign_key_queries;
pub mod object_search;
mod preferences;
mod profile_explorer;
mod query_continuation;
mod schema_diagnostics;
pub mod triggers;

pub use explain::{build_explain_sql, plan_from_page};
pub use my_dbms_connectors::{
    query_is_read_only, write_touched_tables, ExplainPlan, ExplainPlanNode,
    GuardedCellUpdateOutcome, MysqlCancelOutcome, MAX_EXPLAIN_NODES,
};
pub use preferences::{valid_color_tag, ColorTagRecord, PinnedTableRecord, SavedSnippetRecord};
pub use query_continuation::{
    ContinuationFetchOutcome, ContinuationStartOutcome, QueryContinuationGuard,
    QueryContinuationStart, QueryContinuationStore,
};

/// Rust-only first-page outcome for the typed continuation entry points. The
/// legacy `QueryContinuationStart` shape is unchanged for existing callers;
/// this enum additionally surfaces a sacrificed live tab.
#[derive(Debug)]
pub enum QueryContinuationStartOutcome {
    /// The result was buffered normally.
    Started {
        page: TablePageRecord,
        guard: QueryContinuationGuard,
    },
    /// Buffered, but another live tab's buffer was evicted to honor the budget.
    EvictedLiveTab {
        page: TablePageRecord,
        guard: QueryContinuationGuard,
        evicted_id: u64,
    },
    /// The whole result fit on the first page; no guard was created.
    SinglePage { page: TablePageRecord },
}
pub use schema_diagnostics::{SchemaFindingRecord, SchemaFindingSeverity, SchemaScanRecord};

/// Rust-only outcome of one guarded cell write. Unlike the connector-level
/// outcome this also covers engines that cannot run an optimistic compare at
/// all. Not a `UniFFI` record: only the Rune app calls this path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuardedCellWriteOutcome {
    /// The value still matched the loaded snapshot and the write committed.
    Written,
    /// The server value changed since load; nothing was written.
    Conflict {
        loaded: Option<String>,
        server: Option<String>,
        mine: Option<String>,
    },
    /// This connection offers no optimistic compare; nothing was written.
    GuardUnsupported,
}

impl From<GuardedCellUpdateOutcome> for GuardedCellWriteOutcome {
    fn from(outcome: GuardedCellUpdateOutcome) -> Self {
        match outcome {
            GuardedCellUpdateOutcome::Written => Self::Written,
            GuardedCellUpdateOutcome::Conflict {
                loaded,
                server,
                mine,
            } => Self::Conflict {
                loaded,
                server,
                mine,
            },
        }
    }
}

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "ffi";

const LOG_SUBSYSTEM: &str = "dev.mydbms.prototype";
const LOG_CATEGORY: &str = "rust-engine";

/// Temporary analysis flag: while `true`, successful browse and query events
/// also store the rendered/bound SQL text in the local usage-event table so
/// the 1-2 week flow analysis can see full query shapes. Explicitly approved
/// as time-boxed: set this to `false` after the analysis window, then run the
/// idle cleanup (or delete the usage rows) so stored SQL text is pruned.
/// Structured buckets, names, and counts are unaffected by this flag.
pub const USAGE_LOG_RAW_SQL: bool = true;

/// Maximum in-memory usage events buffered before the debounced saver flushes
/// them. Oldest events are dropped with a counter when the saver falls behind.
const MAX_USAGE_BUFFER_EVENTS: usize = 2048;

/// Consecutive flush failures after which a requeued usage batch is counted as
/// dropped instead of being retried again, so a persistently broken store
/// cannot pin a batch in the bounded buffer forever.
const MAX_USAGE_FLUSH_ATTEMPTS: u64 = 3;

/// Hard cap on concurrent in-flight query-run → connection-id mappings. A run
/// registers exactly one entry and its guard removes it on completion, so the
/// map only needs to hold the runs actually outstanding at one instant. The
/// cap is a defensive bound, not an expected operating size.
const MAX_TRACKED_QUERY_RUNS: usize = 256;

/// Contains a panic inside an exported Rust function. `UniFFI`'s generated
/// `extern "C"` shim cannot unwind into the Swift host, so a panic is mapped to
/// an existing typed error instead of aborting the process.
fn catch_export_panic<T, E>(body: impl FnOnce() -> Result<T, E>, on_panic: E) -> Result<T, E> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(result) => result,
        Err(_) => Err(on_panic),
    }
}

/// Builds the engine's Tokio runtime, logging the fixed initialization-failure
/// signal with the open operation's elapsed time.
fn build_engine_runtime(started: Instant) -> Result<tokio::runtime::Runtime, ExplorerError> {
    tokio::runtime::Builder::new_multi_thread()
        // Four workers so pool connects, page fetches, counts, and
        // overview metadata do not serialize behind each other on the
        // previous two-thread pool during parallel tab restore.
        .worker_threads(4)
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| {
            tracing::error!(
                event = "engine_open",
                phase = "end",
                outcome = "failure",
                elapsed_ms = elapsed_ms(started),
                error_kind = "initialization"
            );
            ExplorerError::Initialization
        })
}

/// Initializes the process-global macOS Unified Logging subscriber once.
///
/// Events deliberately use only fixed event names, timings, counts, booleans,
/// schema versions, and stable error categories. Never attach user-provided
/// strings, network endpoints, SQL, credentials, or database contents.
fn initialize_unified_logging() {
    static INITIALIZED: Once = Once::new();
    INITIALIZED.call_once(|| {
        // Keep the GUI stream limited to this engine's fixed-field telemetry.
        // In particular, do not forward SQLx's statement events to Unified
        // Logging: SQL text is unnecessary here and may reveal schema details.
        let target_filter = Targets::new()
            .with_target("my_dbms_ffi", LevelFilter::TRACE)
            .with_default(LevelFilter::OFF);
        let subscriber = tracing_subscriber::registry().with(
            tracing_oslog::OsLogger::new(LOG_SUBSYSTEM, LOG_CATEGORY).with_filter(target_filter),
        );
        // Another host embedding this static library may already have a global
        // subscriber. Preserve that host's choice rather than panicking or
        // falling back to stderr.
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

/// Coarse state of the embedded engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum EngineStatus {
    /// The engine has initialized and can accept commands.
    Ready,
}

/// A bounded snapshot returned in one FFI call.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct EngineHealth {
    /// Current engine state.
    pub status: EngineStatus,
    /// Version of the embedded Rust engine.
    pub version: String,
}

/// Outcome of one captured diagnostic operation at the generated boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum DiagnosticsEventOutcome {
    Success,
    Error,
    Timeout,
}

/// Cache relationship attached to a captured diagnostic signal at the
/// generated boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum DiagnosticsEventCacheState {
    Hit,
    Miss,
    Eviction,
}

/// One captured database statement or engine signal.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct DiagnosticsEventRecord {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub operation: String,
    pub database: Option<String>,
    pub table: Option<String>,
    pub sql: Option<String>,
    pub parameter_count: u32,
    /// Ordered, bounded display values captured only while diagnostics is on.
    pub parameters: Vec<String>,
    pub outcome: DiagnosticsEventOutcome,
    pub duration_us: u64,
    pub rows: Option<u64>,
    pub columns: Option<u64>,
    pub bytes: Option<u64>,
    pub error_kind: Option<String>,
    pub cache_state: Option<DiagnosticsEventCacheState>,
    /// Reuse of the FFI explorer memo. This is not physical `MySQL` connection
    /// reuse; that lower-level signal is intentionally absent.
    pub explorer_reused: Option<bool>,
}

/// Bounded aggregate diagnostics for the current engine session.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct DiagnosticsStatsRecord {
    pub enabled: bool,
    /// Number of events currently retained in the bounded timeline.
    pub event_count: u32,
    pub retained_bytes: u64,
    /// Lifetime counters since the last explicit clear.
    pub recorded_events: u64,
    pub evicted_events: u64,
    pub oversize_dropped_events: u64,
    pub contention_dropped_events: u64,
    pub dropped_events: u64,
    pub statement_count: u64,
    pub success_count: u64,
    pub error_count: u64,
    pub timeout_count: u64,
    pub total_duration_us: u64,
    pub minimum_duration_us: Option<u64>,
    pub maximum_duration_us: Option<u64>,
    pub average_duration_us: Option<u64>,
    pub p50_duration_us: Option<u64>,
    pub p95_duration_us: Option<u64>,
    pub rows_returned: u64,
    pub columns_returned: u64,
    pub bytes_returned: Option<u64>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub explorer_reused_count: u64,
    pub explorer_new_count: u64,
    pub operation_counts: Vec<DiagnosticsOperationCountRecord>,
}

/// Count of captured events by operation name.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct DiagnosticsOperationCountRecord {
    pub operation: String,
    pub count: u64,
}

/// One batch transfer for the diagnostics window.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct DiagnosticsSnapshotRecord {
    pub events: Vec<DiagnosticsEventRecord>,
    pub stats: DiagnosticsStatsRecord,
}

/// Outcome of one idle-only usage-retention pass.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Record)]
pub struct UsageCleanupRecord {
    pub rows_deleted: u64,
    pub bytes_reclaimed_estimate: u64,
}

/// Errors produced while reading engine health metadata.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum EngineHealthError {
    /// The engine version metadata was unexpectedly empty.
    #[error("engine version metadata is unavailable")]
    VersionUnavailable,
}

/// Returns the current health and version of the embedded engine.
///
/// The complete, bounded record crosses FFI in one call. Although Cargo always
/// supplies a package version, the explicit error is retained at the boundary
/// so Swift callers cannot silently ignore initialization failures.
///
/// # Errors
///
/// Returns [`EngineHealthError::VersionUnavailable`] if the embedded engine's
/// build version metadata is empty.
#[uniffi::export]
pub fn engine_health() -> Result<EngineHealth, EngineHealthError> {
    catch_export_panic(
        || engine_health_for_version(env!("CARGO_PKG_VERSION")),
        EngineHealthError::VersionUnavailable,
    )
}

/// Tests a draft connection without opening or modifying local application state.
///
/// This path is used for new profiles, including host/port-only tunnel profiles.
#[uniffi::export]
#[allow(clippy::missing_errors_doc, clippy::needless_pass_by_value)]
pub fn test_draft_connection(input: ConnectionProfileInput) -> Result<(), ExplorerError> {
    catch_export_panic(
        || test_draft_connection_inner(input),
        ExplorerError::Initialization,
    )
}

fn test_draft_connection_inner(input: ConnectionProfileInput) -> Result<(), ExplorerError> {
    let profile = profile_from_input(&input)?;
    let started = Instant::now();
    let default_database_present = profile.default_database().is_some();
    tracing::info!(
        event = "connection_test",
        phase = "start",
        source = "draft",
        default_database_present
    );
    // No persistent store is opened on this draft path, so the draft test
    // always uses the connector's built-in timeout defaults.
    let target = ProfileTarget::resolve(&profile, input.password, None, None)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| ExplorerError::Initialization)?;
    let result = runtime.block_on(async {
        let explorer = match target {
            ProfileTarget::MySql(config) => ProfileExplorer::MySql(
                MySqlExplorer::connect(&config)
                    .await
                    .map_err(|error| map_connection_error(&error))?,
            ),
            ProfileTarget::D1 {
                database,
                account_id,
                access_mode,
            } => d1_profile_explorer(database, account_id, access_mode),
        };
        verify_profile_connection(&explorer, profile.default_database()).await
    });
    log_connection_test_result(&result, started, "draft");
    result
}

/// Client-side access level stored in and returned by a connection profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum ProfileAccessMode {
    ReadOnly,
    ReadWrite,
}

/// TLS policy stored in and returned by a connection profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum ProfileTlsMode {
    Disabled,
    Preferred,
    Required,
}

/// Database engine behind a connection profile.
///
/// `D1` profiles reach Cloudflare D1 through the `wrangler` CLI: their
/// `default_database` is the D1 database name and host/port/TLS are unused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum ProfileEngine {
    MySql,
    D1,
}

/// A saved connection profile returned to Swift. Passwords never appear here.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct ConnectionProfileRecord {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub access_mode: ProfileAccessMode,
    pub tls_mode: ProfileTlsMode,
    pub default_database: Option<String>,
    /// Optional one-level grouping label. Empty groups are not persisted.
    pub folder: Option<String>,
    pub engine: ProfileEngine,
    /// Cloudflare account ID for `D1` profiles, when the default account is not used.
    pub d1_account_id: Option<String>,
}

/// Input used to save a connection profile.
///
/// Cleartext passwords are accepted only by this local-prototype input and are
/// stored in the private `SQLite` credential table. They are never returned or
/// interpolated into an error message.
#[derive(Clone, uniffi::Record)]
pub struct ConnectionProfileInput {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub replace_saved_password: bool,
    pub access_mode: ProfileAccessMode,
    pub tls_mode: ProfileTlsMode,
    pub default_database: Option<String>,
    /// Optional one-level grouping label for the saved connection.
    pub folder: Option<String>,
    pub engine: ProfileEngine,
    /// Cloudflare account ID for `D1` profiles. Empty means the wrangler default.
    pub d1_account_id: Option<String>,
}

impl std::fmt::Debug for ConnectionProfileInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionProfileInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("replace_saved_password", &self.replace_saved_password)
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .field("default_database", &self.default_database)
            .field("folder", &self.folder)
            .field("engine", &self.engine)
            .field("d1_account_id", &self.d1_account_id)
            .finish()
    }
}

/// A description of one table column.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableColumnRecord {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub column_key: String,
    pub is_auto_increment: bool,
}

/// One named, ordered index definition for the table overview.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableIndexRecord {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub index_type: String,
    /// `InnoDB` reports this as an estimate; it stays `None` until the server
    /// has analyzed the table at least once.
    pub cardinality: Option<u64>,
}

/// Table-level statistics and descriptive properties.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableStatsRecord {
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
    pub charset: Option<String>,
    /// The next value the auto-increment column will hand out.
    pub auto_increment_next: Option<u64>,
}

/// Complete bounded metadata for one selected table.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableOverviewRecord {
    pub columns: Vec<TableColumnRecord>,
    pub indexes: Vec<TableIndexRecord>,
    pub stats: TableStatsRecord,
}

/// The single value type stored in one column chunk.
///
/// The chunk preserves the source type so Swift does not have to infer
/// numeric, binary, date/time, or JSON semantics from a display string.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum ColumnKind {
    Null,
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

/// All values of one column for a bounded page, transferred column-wise.
///
/// Exactly one of the value vectors is populated per chunk (empty for a fully
/// `NULL` column). `null_bitmap` stores one bit per row, LSB-first; a set bit
/// marks a `NULL` whose slot is omitted from the populated vector.
/// `truncated_bitmap` applies only to `Text`, `Json`, and `Bytes` chunks.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ColumnChunk {
    pub kind: ColumnKind,
    pub null_bitmap: Vec<u8>,
    pub int64_values: Vec<i64>,
    pub float64_values: Vec<f64>,
    pub string_values: Vec<String>,
    pub binary_values: Vec<Vec<u8>>,
    pub truncated_bitmap: Vec<u8>,
}

/// Page sizes presented by the native grid. No arbitrary unbounded size crosses FFI.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum BrowsePageSize {
    TwentyFive,
    Fifty,
    OneHundred,
    TwoHundred,
}

/// Direction for the one active table sort.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum TableSortDirection {
    Ascending,
    Descending,
}

/// Supported simple table-filter operations. Ordered comparisons compare the
/// column natively rather than casting to text (see
/// `my_dbms_connectors::build_page_query`), preserving index usage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum TableFilterOperator {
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

/// Single-column sort, used both as a request input and as the resolved
/// `effective_sort` reported back on a page.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableSortInput {
    pub column: String,
    pub direction: TableSortDirection,
}

/// One filter row. Null operators require no value.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableFilterInput {
    pub column: String,
    pub operator: TableFilterOperator,
    pub value: Option<String>,
    pub second_value: Option<String>,
}

/// One bounded offset-page request.
///
/// `filters` are combined with AND. `default_sort` is the caller's
/// Settings-configured fallback sort, applied only when `sort` is absent and
/// `default_sort`'s column exists on the table; see
/// `my_dbms_connectors::resolve_effective_sort`.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableBrowseInput {
    pub offset: u64,
    pub page_size: BrowsePageSize,
    pub sort: Option<TableSortInput>,
    pub filters: Vec<TableFilterInput>,
    pub default_sort: Option<TableSortInput>,
}

/// A table's durable last-used filters and sort.
///
/// Navigation preference only: restored on fresh table opens so previously
/// debugged filters survive relaunches. Never contains credentials or rows.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableBrowsePreferenceRecord {
    pub filters: Vec<TableFilterInput>,
    pub sort: Option<TableSortInput>,
}

/// How many rows the current browse filters match in total.
#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableRowCountRecord {
    pub value: u64,
    /// `false` when `value` is an optimizer estimate rather than a measured
    /// `COUNT(*)`. The UI must mark an estimate as approximate.
    pub is_exact: bool,
}

/// One bounded page for the table grid.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TablePageRecord {
    /// Present when the caller does not already have this schema generation.
    /// A missing value is intentional: the caller should reuse its cached
    /// columns for `schema_generation`.
    pub columns: Option<Vec<TableColumnRecord>>,
    /// Column-wise values. One chunk per column with `row_count` logical
    /// entries; per-column typing removes the per-cell discriminant from the
    /// ABI transfer entirely.
    pub column_chunks: Vec<ColumnChunk>,
    pub offset: u64,
    pub page_size: u32,
    pub has_more: bool,
    pub connection_acquire_ms: u64,
    pub metadata_ms: u64,
    pub query_decode_ms: u64,
    pub pool_reused: bool,
    pub row_count: u32,
    pub column_count: u32,
    /// Stable fingerprint of the table's column layout. It changes only when
    /// column metadata changes, not when rows or browse controls change.
    pub schema_generation: u64,
    /// The sort actually applied: explicit, `default_sort` fallback, a
    /// detected heuristic timestamp sort, or `None`.
    pub effective_sort: Option<TableSortInput>,
}

/// A keyset-continuable grid page returned by [`ExplorerEngine::browse_keyset_page_in_session`].
/// This record is Rust-only and is not part of the `UniFFI` surface: the exported
/// `TablePageRecord` and `TableBrowseInput` are deliberately unchanged. The
/// Rune app carries `next_primary_key` in its process-lifetime per-tab browse
/// state and passes it back as the continuation cursor on the next sequential
/// page. Ineligible requests (custom sort, key-less table, page jump) fall back
/// to OFFSET inside the connector and report no cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct KeysetBrowsePageRecord {
    pub page: TablePageRecord,
    pub next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
}

/// The last successful browse state for one table in one UI tab.
///
/// This is deliberately process-only. It never enters `SQLite` and the tab ID
/// keeps two tabs looking at the same table from sharing a debugging snapshot.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TableBrowseSessionRecord {
    pub input: TableBrowseInput,
    pub page: TablePageRecord,
}

/// One ordered primary-key component for a cell update.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct PrimaryKeyValueInput {
    pub column: String,
    pub value: String,
}

/// One bounded request for a page of complete row values.
///
/// `after_primary_key` is an exclusive lower bound in primary-key order, so a
/// caller walks the table forward instead of by row offset. `offset` applies
/// only to a table with no primary key, where no cursor exists.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableExportInput {
    pub after_primary_key: Option<Vec<PrimaryKeyValueInput>>,
    pub offset: u64,
    pub page_size: u32,
}

/// One bounded page of complete row values for a complete-table export.
///
/// Values are whole, never bounded previews. `next_primary_key` is where the
/// following page starts; it is `None` once the table is exhausted and for
/// every page of a table with no primary key, where the caller must instead
/// advance by row count.
#[derive(Clone, uniffi::Record)]
pub struct TableExportPageRecord {
    pub columns: Option<Vec<TableColumnRecord>>,
    pub column_chunks: Vec<ColumnChunk>,
    pub page_size: u32,
    pub has_more: bool,
    pub next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
    pub connection_acquire_ms: u64,
    pub metadata_ms: u64,
    pub query_decode_ms: u64,
    pub pool_reused: bool,
    pub row_count: u32,
    pub column_count: u32,
    pub schema_generation: u64,
}

/// Typed, bounded command for updating one table cell. `new_value = None`
/// writes SQL `NULL`.
#[derive(Clone, uniffi::Record)]
pub struct CellUpdateInput {
    pub target_column: String,
    pub primary_key_values: Vec<PrimaryKeyValueInput>,
    pub new_value: Option<String>,
}

/// Typed request for loading one complete cell value into the focused value
/// inspector. The row identity is always an ordered complete primary key.
#[derive(Clone, uniffi::Record)]
pub struct CellReadInput {
    pub target_column: String,
    pub primary_key_values: Vec<PrimaryKeyValueInput>,
}

/// One row's complete, ordered primary-key identity for a delete request.
#[derive(Clone, uniffi::Record)]
pub struct RowDeleteRowInput {
    pub primary_key_values: Vec<PrimaryKeyValueInput>,
}

/// Typed, bounded command for deleting one or more table rows.
#[derive(Clone, uniffi::Record)]
pub struct RowDeleteInput {
    pub rows: Vec<RowDeleteRowInput>,
}

/// One bounded ad-hoc read query.
#[derive(Clone, uniffi::Record)]
pub struct QueryInput {
    pub sql: String,
    pub row_limit: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum SqlCompletionKind {
    Keyword,
    Table,
    Column,
}

/// One autocomplete suggestion for the SQL editor.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct SqlCompletionRecord {
    pub kind: SqlCompletionKind,
    pub label: String,
    pub detail: String,
}

/// A bounded database catalog snapshot with explicit truncation metadata.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct DatabaseCatalogRecord {
    pub databases: Vec<String>,
    pub has_more: bool,
}

/// A bounded table catalog snapshot with explicit truncation metadata.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TableCatalogRecord {
    pub tables: Vec<String>,
    pub has_more: bool,
}

/// One durable global quick-connect destination. The profile/database pair is
/// unique; `table_name` is the latest table recorded for that pair.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct RecentQuickConnectRecord {
    pub profile_id: String,
    pub database_name: String,
    pub table_name: String,
}

/// One durable global visited-table destination. The full
/// profile/database/table triple is unique; revisits promote it.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct RecentVisitedTableRecord {
    pub profile_id: String,
    pub database_name: String,
    pub table_name: String,
}

/// Stable, redacted errors from profile and explorer operations.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum ExplorerError {
    #[error("connection profile is invalid")]
    InvalidProfile,
    #[error("connection profile was not found")]
    ProfileNotFound,
    #[error("persistent state operation failed")]
    Persistence,
    #[error("database connection failed")]
    Connection,
    #[error("database explorer operation failed")]
    Explorer,
    #[error("database operation timed out")]
    OperationTimedOut,
    #[error("embedded engine could not initialize")]
    Initialization,
    #[error("connection profile is read-only")]
    ReadOnly,
    #[error("cell update request is invalid")]
    InvalidCellUpdate,
    #[error("row delete request is invalid")]
    InvalidRowDelete,
    #[error("query statement is not allowed on this connection")]
    InvalidQuery,
    #[error("query result could not be decoded")]
    QueryDecode,
    #[error("a write did not affect exactly one row; nothing was changed")]
    RowCountMismatch,
    #[error("connection timeout must be between 1 and 600 seconds")]
    InvalidConnectionTimeout,
}

/// Stateful native engine for the profile editor and table explorer.
///
/// Every public method transfers a bounded snapshot. `SQLite` holds application
/// state only; catalog metadata and table pages are intentionally not persisted.
#[derive(uniffi::Object)]
pub struct ExplorerEngine {
    store: Mutex<PersistentStore>,
    /// Memory-only recorder shared by every pool owned by this engine.
    diagnostics: Arc<DiagnosticsRecorder>,
    /// Memoized connection pools keyed by profile, each stamped with the
    /// profile-mutation epoch it was built from (see [`Self::pool_epoch`]).
    explorers: Mutex<PoolMemo<ProfileExplorer>>,
    table_sessions: Mutex<TableSessionCache>,
    /// Bounded, process-lifetime SQL result continuations. Never persisted.
    query_continuations: Arc<query_continuation::QueryContinuationStore>,
    /// Maps an app-owned query-run token (profile id + generation) to the
    /// server connection id of the query currently in flight for that run.
    /// Entries are inserted when a tracked query captures its id and removed by
    /// a guard when that query finishes, so a stale run can never resolve to a
    /// connection that the pool has since reused. Never persisted.
    query_run_connection_ids: QueryConnectionIds,
    /// In-memory usage-event buffer. Browse/query/probe hooks push small
    /// structs here (string clones plus integers, no I/O); the debounced
    /// saver path (`write_app_setting`) flushes them to `SQLite`. Never flushed
    /// on the decode or query path.
    usage_buffer: Mutex<VecDeque<BufferedUsageEvent>>,
    /// Consecutive failed flush attempts. A requeued batch is counted as
    /// dropped only after this many failures, so a transient `SQLITE_BUSY`
    /// cannot silently lose a whole batch.
    usage_flush_failures: AtomicU64,
    /// Events dropped because the saver fell behind a full buffer.
    usage_dropped: AtomicU64,
    /// Memo of profile display names for usage enrichment, filled at flush
    /// time so the browse path never reads `SQLite`. Invalidated with pools.
    profile_name_memo: Mutex<HashMap<String, Option<String>>>,
    /// Process-lifetime memo of per-table column metadata. The durable `SQLite`
    /// schema cache already avoids the network query, but re-reading it (`SQLite`
    /// round trip + JSON decode under the global store mutex) on every page
    /// fetch is pure repetition; schemas rarely change within a session.
    ///
    /// Entries are coherent across engines and processes through
    /// [`SchemaMemo::data_version`]: when another connection commits to the
    /// shared store file, the whole memo is discarded before its next use.
    schema_memo: Mutex<SchemaMemo>,
    /// Process-lifetime memo of decoded table catalogs, validated against the
    /// same store epoch as [`Self::schema_memo`]. Completion reads the active
    /// database's catalog on every keystroke burst, so the `SQLite` read +
    /// JSON decode must not repeat per call.
    table_catalog_memo: Mutex<TableCatalogMemo>,
    /// Bumped whenever schema or catalog data visible to completion may have
    /// changed. Completion candidates are keyed by this generation so a
    /// concurrent schema change can never mix old columns with new table names.
    schema_generation: AtomicU64,
    /// Process-lifetime completion result cache keyed by profile, database and
    /// [`Self::schema_generation`]. Validated against the store version it was
    /// built from so external writes are never masked by a cache hit.
    completion_memo: Mutex<CompletionMemo>,
    /// Bumped while the store lock is held by every profile save or delete.
    /// A pool build that started before a mutation must never publish its
    /// explorer after the mutation: the config it read is already obsolete,
    /// and caching it would resurrect stale credentials indefinitely.
    pool_epoch: AtomicU64,
    runtime: tokio::runtime::Runtime,
}

/// Profile-keyed connection-pool memo guarded by a mutation epoch.
///
/// A pool may only be served or published while no profile save/delete has
/// happened since its configuration was read. This closes the resurrection
/// window where a slow `connect()` started before a profile edit would finish
/// afterwards and permanently reinstall an obsolete pool.
struct PoolMemo<E> {
    entries: HashMap<String, PoolEntry<E>>,
}

impl<E> Default for PoolMemo<E> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

impl<E> PoolMemo<E> {
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Clone)]
struct PoolEntry<E> {
    value: E,
    epoch: u64,
}

/// One app-owned query-run identity: profile id plus the run's generation.
type QueryRunKey = (String, u64);
/// Slot holding the server connection id captured for one in-flight run.
type QueryConnectionSlot = Arc<Mutex<Option<u64>>>;
/// Shared map of in-flight run identities to their connection-id slots.
type QueryConnectionIds = Arc<Mutex<HashMap<QueryRunKey, QueryConnectionSlot>>>;

/// Removes one run's connection-id mapping when the tracked query finishes.
///
/// Holding this guard for exactly the in-flight window makes the mapping mean
/// "this connection is running this run right now", not "a query once ran
/// here". Dropping it on every completion path (including errors and client
/// cancellation) prevents a later Stop click from killing a connection the
/// pool has already reused for unrelated work.
struct QueryRunConnectionGuard {
    map: QueryConnectionIds,
    key: QueryRunKey,
    /// The exact slot this guard registered. A re-registration under the same
    /// key installs a different slot; this guard must not remove that newer
    /// mapping when it eventually drops.
    slot: QueryConnectionSlot,
}

impl Drop for QueryRunConnectionGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.map.lock() {
            let still_ours = map
                .get(&self.key)
                .is_some_and(|current| Arc::ptr_eq(current, &self.slot));
            if still_ours {
                map.remove(&self.key);
            }
        }
    }
}

impl<E: Clone> PoolMemo<E> {
    /// Returns the cached pool only when it was built for the current epoch.
    /// A stale entry is evicted so failed reconnects cannot leave dead pools
    /// behind.
    fn get(&mut self, profile_id: &str, epoch: u64) -> Option<E> {
        match self.entries.get(profile_id) {
            Some(entry) if entry.epoch == epoch => Some(entry.value.clone()),
            Some(_) => {
                self.entries.remove(profile_id);
                None
            }
            None => None,
        }
    }

    /// Publishes a freshly built pool. When the profile mutated during the
    /// connection handshake (`built_epoch != current_epoch`), the config is
    /// already obsolete: nothing is cached and any stale entry is dropped.
    fn publish(&mut self, profile_id: String, value: E, built_epoch: u64, current_epoch: u64) {
        if built_epoch != current_epoch {
            self.entries.remove(&profile_id);
            return;
        }
        self.entries.insert(
            profile_id,
            PoolEntry {
                value,
                epoch: built_epoch,
            },
        );
    }

    fn remove(&mut self, profile_id: &str) {
        self.entries.remove(profile_id);
    }
}

const TABLE_SESSION_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;

type SchemaMemoKey = (String, String, String);
type SchemaMemoValue = Arc<Vec<ColumnDescription>>;

/// In-process column-metadata memo plus the store epoch it is valid for.
///
/// `data_version` is `PRAGMA data_version` as seen by this engine's own
/// connection; `SQLite` bumps it when some *other* connection commits to the
/// same database file. A mismatch therefore means an external write (another
/// engine or process) may have replaced cached schema rows, so every entry
/// must be dropped before it can mask fresher durable data.
///
/// `primary_keys` carries the ordered primary-key column names alongside the
/// columns: the key order comes from `information_schema.statistics` and
/// cannot be re-derived from ordinal column metadata, so caching it removes
/// one metadata query per cell write, inspect, and delete after the first.
#[derive(Default)]
struct SchemaMemo {
    data_version: i64,
    entries: HashMap<SchemaMemoKey, SchemaMemoValue>,
    entry_versions: HashMap<SchemaMemoKey, i64>,
    primary_keys: HashMap<SchemaMemoKey, Arc<Vec<String>>>,
    primary_key_versions: HashMap<SchemaMemoKey, i64>,
    /// Single-column foreign keys, fetched once per table and kept only in
    /// process memory. Never written to the durable schema cache.
    foreign_keys: HashMap<SchemaMemoKey, Arc<Vec<ForeignKeyDescription>>>,
    foreign_key_versions: HashMap<SchemaMemoKey, i64>,
    usage: HashMap<SchemaMemoKey, u64>,
    usage_counter: u64,
}

impl SchemaMemo {
    /// Drops only entries stamped against a store version other than `current`.
    /// Entries already rebuilt against `current` survive, so an unrelated
    /// external write no longer forces every cached table to be resolved again.
    fn sync_version(&mut self, current: i64) -> bool {
        if self.data_version == current {
            return false;
        }
        self.entries
            .retain(|key, _| self.entry_versions.get(key) == Some(&current));
        self.entry_versions.retain(|_, version| *version == current);
        self.primary_keys
            .retain(|key, _| self.primary_key_versions.get(key) == Some(&current));
        self.primary_key_versions
            .retain(|_, version| *version == current);
        self.foreign_keys
            .retain(|key, _| self.foreign_key_versions.get(key) == Some(&current));
        self.foreign_key_versions
            .retain(|_, version| *version == current);
        self.usage.retain(|key, _| {
            self.entries.contains_key(key)
                || self.primary_keys.contains_key(key)
                || self.foreign_keys.contains_key(key)
        });
        self.data_version = current;
        true
    }

    fn touch(&mut self, key: &SchemaMemoKey) {
        self.usage_counter = self.usage_counter.wrapping_add(1);
        self.usage.insert(key.clone(), self.usage_counter);
    }

    /// Evicts the single least-recently-used entry when the combined column,
    /// primary-key and foreign-key memo has reached its cap, instead of
    /// discarding everything.
    fn evict_if_full(&mut self) -> bool {
        if self.entries.len() + self.primary_keys.len() + self.foreign_keys.len()
            < SCHEMA_MEMO_MAX_ENTRIES
        {
            return false;
        }
        let Some(victim) = self
            .usage
            .iter()
            .filter(|(key, _)| {
                self.entries.contains_key(*key)
                    || self.primary_keys.contains_key(*key)
                    || self.foreign_keys.contains_key(*key)
            })
            .min_by_key(|(_, counter)| **counter)
            .map(|(key, _)| (*key).clone())
        else {
            return false;
        };
        self.remove(&victim);
        true
    }

    fn insert_columns(
        &mut self,
        key: &SchemaMemoKey,
        value: SchemaMemoValue,
        version: i64,
    ) -> bool {
        let evicted = if self.entries.contains_key(key) {
            false
        } else {
            self.evict_if_full()
        };
        self.entry_versions.insert(key.clone(), version);
        self.entries.insert(key.clone(), value);
        self.touch(key);
        evicted
    }

    fn insert_primary_keys(
        &mut self,
        key: &SchemaMemoKey,
        value: Arc<Vec<String>>,
        version: i64,
    ) -> bool {
        let evicted = if self.primary_keys.contains_key(key) {
            false
        } else {
            self.evict_if_full()
        };
        self.primary_key_versions.insert(key.clone(), version);
        self.primary_keys.insert(key.clone(), value);
        self.touch(key);
        evicted
    }

    fn insert_foreign_keys(
        &mut self,
        key: &SchemaMemoKey,
        value: Arc<Vec<ForeignKeyDescription>>,
        version: i64,
    ) -> bool {
        let evicted = if self.foreign_keys.contains_key(key) {
            false
        } else {
            self.evict_if_full()
        };
        self.foreign_key_versions.insert(key.clone(), version);
        self.foreign_keys.insert(key.clone(), value);
        self.touch(key);
        evicted
    }

    fn remove(&mut self, key: &SchemaMemoKey) {
        self.entries.remove(key);
        self.entry_versions.remove(key);
        self.primary_keys.remove(key);
        self.primary_key_versions.remove(key);
        self.foreign_keys.remove(key);
        self.foreign_key_versions.remove(key);
        self.usage.remove(key);
    }

    fn retain_profile(&mut self, profile_id: &str) {
        self.entries
            .retain(|(profile, _, _), _| profile != profile_id);
        self.entry_versions
            .retain(|(profile, _, _), _| profile != profile_id);
        self.primary_keys
            .retain(|(profile, _, _), _| profile != profile_id);
        self.primary_key_versions
            .retain(|(profile, _, _), _| profile != profile_id);
        self.foreign_keys
            .retain(|(profile, _, _), _| profile != profile_id);
        self.foreign_key_versions
            .retain(|(profile, _, _), _| profile != profile_id);
        self.usage
            .retain(|(profile, _, _), _| profile != profile_id);
    }

    fn retain_database(&mut self, profile_id: &str, database: &str) {
        let matches = |key: &SchemaMemoKey| key.0 == profile_id && key.1 == database;
        self.entries.retain(|key, _| !matches(key));
        self.entry_versions.retain(|key, _| !matches(key));
        self.primary_keys.retain(|key, _| !matches(key));
        self.primary_key_versions.retain(|key, _| !matches(key));
        self.foreign_keys.retain(|key, _| !matches(key));
        self.foreign_key_versions.retain(|key, _| !matches(key));
        self.usage.retain(|key, _| !matches(key));
    }
}

/// Upper bound for the in-process column-metadata memo. A bounded LRU evicts
/// only the least-recently-used entry once the cap is reached.
const SCHEMA_MEMO_MAX_ENTRIES: usize = 2048;

type TableCatalogMemoKey = (String, String);
type TableCatalogMemoValue = Arc<CachedTableCatalog>;

/// In-process memo of decoded per-database table catalogs plus the store epoch
/// it is valid for, mirroring [`SchemaMemo`]: a `PRAGMA data_version` mismatch
/// from an external write drops every stale entry before it can mask fresher
/// durable data, while entries already rebuilt against the new version survive.
#[derive(Default)]
struct TableCatalogMemo {
    data_version: i64,
    entries: HashMap<TableCatalogMemoKey, TableCatalogMemoValue>,
    versions: HashMap<TableCatalogMemoKey, i64>,
    usage: HashMap<TableCatalogMemoKey, u64>,
    usage_counter: u64,
}

impl TableCatalogMemo {
    fn sync_version(&mut self, current: i64) -> bool {
        if self.data_version == current {
            return false;
        }
        self.entries
            .retain(|key, _| self.versions.get(key) == Some(&current));
        self.versions.retain(|_, version| *version == current);
        self.usage.retain(|key, _| self.entries.contains_key(key));
        self.data_version = current;
        true
    }

    fn touch(&mut self, key: &TableCatalogMemoKey) {
        self.usage_counter = self.usage_counter.wrapping_add(1);
        self.usage.insert(key.clone(), self.usage_counter);
    }

    fn insert(
        &mut self,
        key: &TableCatalogMemoKey,
        value: TableCatalogMemoValue,
        version: i64,
    ) -> bool {
        let evicted = if self.entries.contains_key(key) {
            false
        } else if self.entries.len() >= TABLE_CATALOG_MEMO_MAX_ENTRIES {
            match self
                .usage
                .iter()
                .filter(|(entry, _)| self.entries.contains_key(*entry))
                .min_by_key(|(_, counter)| **counter)
                .map(|(entry, _)| (*entry).clone())
            {
                Some(victim) => {
                    self.remove(&victim);
                    true
                }
                None => false,
            }
        } else {
            false
        };
        self.versions.insert(key.clone(), version);
        self.entries.insert(key.clone(), value);
        self.touch(key);
        evicted
    }

    fn remove(&mut self, key: &TableCatalogMemoKey) {
        self.entries.remove(key);
        self.versions.remove(key);
        self.usage.remove(key);
    }

    fn retain_profile(&mut self, profile_id: &str) {
        self.entries.retain(|(profile, _), _| profile != profile_id);
        self.versions
            .retain(|(profile, _), _| profile != profile_id);
        self.usage.retain(|(profile, _), _| profile != profile_id);
    }
}

/// One cached completion result, valid only for the exact store version and
/// editor state it was computed from. A generation bump is the coarse fence;
/// the store version closes the window where an external write is not yet
/// reflected by the per-scope memos.
struct CompletionCacheEntry {
    data_version: i64,
    sql_text: String,
    caret: u64,
    active_table: Option<String>,
    result: Arc<Vec<SqlCompletionRecord>>,
}

/// Process-lifetime completion cache keyed by profile, database and schema
/// generation. Entries whose generation is no longer current are dropped on the
/// next bump so a completion cannot mix stale columns with fresh table names.
#[derive(Default)]
struct CompletionMemo {
    entries: HashMap<(String, String, u64), CompletionCacheEntry>,
}

impl CompletionMemo {
    /// Looks up by borrowed fields so repeated keystrokes do not allocate the
    /// profile, database or SQL strings on the hit path. All inputs are needed
    /// to validate one cached result, so grouping them would only add indirection.
    #[allow(clippy::too_many_arguments)]
    fn lookup(
        &self,
        profile_id: &str,
        database: &str,
        generation: u64,
        data_version: i64,
        sql_text: &str,
        caret: u64,
        active_table: Option<&str>,
    ) -> Option<Arc<Vec<SqlCompletionRecord>>> {
        self.entries
            .iter()
            .find(|((profile, db, entry_generation), _)| {
                profile == profile_id && db == database && *entry_generation == generation
            })
            .and_then(|(_, entry)| {
                if entry.data_version == data_version
                    && entry.sql_text == sql_text
                    && entry.caret == caret
                    && entry.active_table.as_deref() == active_table
                {
                    Some(Arc::clone(&entry.result))
                } else {
                    None
                }
            })
    }
}

/// Upper bound for the process-lifetime table-catalog memo. A bounded LRU
/// evicts only the least-recently-used entry once the cap is reached.
const TABLE_CATALOG_MEMO_MAX_ENTRIES: usize = 256;

/// Upper bound for the process-lifetime completion result cache. Results are
/// cheap to recompute, so a whole-cache reset on overflow is sufficient.
const COMPLETION_MEMO_MAX_ENTRIES: usize = 128;

/// Completion resolves columns for at most this many referenced tables per
/// request, keeping the worst case bounded for wide statements.
const MAX_COMPLETION_REFERENCED_TABLES: usize = 8;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TableSessionKey {
    session_id: String,
    profile_id: String,
    database: String,
    table: String,
}

/// One buffered usage event plus the transient profile id used at flush time
/// to resolve the display name. The id never reaches `SQLite`; only the
/// analyst-approved name is persisted.
struct BufferedUsageEvent {
    event: UsageEvent,
    profile_id: Option<String>,
}

struct TableSessionEntry {
    input: TableBrowseInput,
    /// Request continuation cursor. Together with `input` it is the effective
    /// cache key: two pages of the same table at different keyset positions
    /// must not share a retained snapshot. `None` for ordinary OFFSET pages.
    cursor: Option<Vec<PrimaryKeyValueInput>>,
    /// Cursor the retained page hands back so a restored page can continue.
    next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
    /// Rust-only ordered secondary sort keys. Process-lifetime cache identity
    /// only: a single-sort input and the same input with extra secondary keys
    /// must never share a retained snapshot. Empty for every legacy caller.
    extra_sorts: Vec<TableSortInput>,
    page: Arc<TablePageRecord>,
    byte_count: usize,
    last_used: u64,
}

#[derive(Default)]
struct TableSessionCache {
    entries: HashMap<TableSessionKey, TableSessionEntry>,
    stored_bytes: usize,
    usage_counter: u64,
}

impl TableSessionCache {
    fn matching_page(
        &mut self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
    ) -> Option<Arc<TablePageRecord>> {
        self.matching_page_with_cursor_and_sorts(key, input, None, &[])
            .map(|(page, _)| page)
    }

    /// Cursor-aware hit path for Rust-only keyset callers. The cursor is part
    /// of the identity, so returning to a visited keyset page reuses its
    /// retained snapshot while a different cursor is a miss.
    fn matching_page_with_cursor(
        &mut self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
    ) -> Option<(Arc<TablePageRecord>, Option<Vec<PrimaryKeyValueInput>>)> {
        self.matching_page_with_cursor_and_sorts(key, input, cursor, &[])
    }

    /// Full-identity hit path. The ordered secondary sort keys are part of the
    /// cache key so a single-sort page and a multi-sort page never share a
    /// retained snapshot.
    fn matching_page_with_cursor_and_sorts(
        &mut self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
        extra_sorts: &[TableSortInput],
    ) -> Option<(Arc<TablePageRecord>, Option<Vec<PrimaryKeyValueInput>>)> {
        let usage = self.next_usage();
        let entry = self.entries.get_mut(key)?;
        if entry.input != *input
            || entry.cursor.as_deref() != cursor
            || entry.extra_sorts.as_slice() != extra_sorts
        {
            return None;
        }
        entry.last_used = usage;
        Some((Arc::clone(&entry.page), entry.next_primary_key.clone()))
    }

    /// Hit probe plus the stored prior request in one lock scope. On a hit the
    /// prior input is not cloned because the caller returns immediately.
    fn matching_page_with_prior(
        &mut self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
    ) -> (Option<Arc<TablePageRecord>>, Option<TableBrowseInput>) {
        let page = self.matching_page(key, input);
        let prior = if page.is_none() {
            self.prior_input(key)
        } else {
            None
        };
        (page, prior)
    }

    /// Multi-sort counterpart of [`Self::matching_page_with_prior`].
    fn matching_page_with_prior_and_sorts(
        &mut self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
        extra_sorts: &[TableSortInput],
    ) -> (Option<Arc<TablePageRecord>>, Option<TableBrowseInput>) {
        let page = self
            .matching_page_with_cursor_and_sorts(key, input, None, extra_sorts)
            .map(|(page, _)| page);
        let prior = if page.is_none() {
            self.prior_input(key)
        } else {
            None
        };
        (page, prior)
    }

    /// Refreshes recency and hands back the shared page so the caller can
    /// copy it into an owned FFI record after releasing the cache lock.
    fn restore_shared(
        &mut self,
        key: &TableSessionKey,
    ) -> Option<(TableBrowseInput, Arc<TablePageRecord>)> {
        let usage = self.next_usage();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = usage;
        Some((entry.input.clone(), Arc::clone(&entry.page)))
    }

    #[cfg(test)]
    fn restore(&mut self, key: &TableSessionKey) -> Option<TableBrowseSessionRecord> {
        self.restore_shared(key)
            .map(|(input, page)| TableBrowseSessionRecord {
                input,
                page: unwrap_or_clone_arc(page),
            })
    }

    /// Returns the stored page's schema generation only when the request is
    /// byte-identical, mirroring `matching_page`'s hit rule without cloning.
    fn probe(&self, key: &TableSessionKey, input: &TableBrowseInput) -> Option<u64> {
        self.probe_with_cursor(key, input, None)
    }

    /// Generation probe matching `matching_page_with_cursor`'s hit rule.
    fn probe_with_cursor(
        &self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
    ) -> Option<u64> {
        self.probe_with_cursor_and_sorts(key, input, cursor, &[])
    }

    /// Multi-sort generation probe sharing `matching_page_with_cursor_and_sorts`'s
    /// full cache identity.
    fn probe_with_cursor_and_sorts(
        &self,
        key: &TableSessionKey,
        input: &TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
        extra_sorts: &[TableSortInput],
    ) -> Option<u64> {
        let entry = self.entries.get(key)?;
        if entry.input != *input
            || entry.cursor.as_deref() != cursor
            || entry.extra_sorts.as_slice() != extra_sorts
        {
            return None;
        }
        Some(entry.page.schema_generation)
    }

    /// Returns the stored request for one session key, if any. Backs usage
    /// transition detection (filter apply/clear, sort apply, table open)
    /// without a database round trip.
    fn prior_input(&self, key: &TableSessionKey) -> Option<TableBrowseInput> {
        self.entries.get(key).map(|entry| entry.input.clone())
    }

    #[cfg(test)]
    fn insert(
        &mut self,
        key: TableSessionKey,
        input: TableBrowseInput,
        page: Arc<TablePageRecord>,
    ) -> usize {
        self.insert_with_cursor_and_sorts(key, input, None, None, Vec::new(), page)
    }

    /// Insert with an estimate computed before taking the lock, so the hot
    /// browse path never walks every cell while holding the session mutex.
    fn insert_with_estimated_bytes(
        &mut self,
        key: TableSessionKey,
        input: TableBrowseInput,
        page: Arc<TablePageRecord>,
        byte_count: usize,
    ) -> usize {
        self.insert_with_estimated_bytes_and_sorts(key, input, Vec::new(), page, byte_count)
    }

    /// Multi-sort insert with a precomputed byte estimate.
    fn insert_with_estimated_bytes_and_sorts(
        &mut self,
        key: TableSessionKey,
        input: TableBrowseInput,
        extra_sorts: Vec<TableSortInput>,
        page: Arc<TablePageRecord>,
        byte_count: usize,
    ) -> usize {
        self.remove(&key);
        if byte_count > TABLE_SESSION_CACHE_MAX_BYTES {
            return 0;
        }
        let mut evictions = 0;
        while self.stored_bytes.saturating_add(byte_count) > TABLE_SESSION_CACHE_MAX_BYTES {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.remove(&victim);
            evictions += 1;
        }
        let last_used = self.next_usage();
        self.entries.insert(
            key,
            TableSessionEntry {
                input,
                cursor: None,
                next_primary_key: None,
                extra_sorts,
                page,
                byte_count,
                last_used,
            },
        );
        self.stored_bytes = self.stored_bytes.saturating_add(byte_count);
        evictions
    }

    /// Inserts a page together with the request cursor that produced it and
    /// the cursor to continue past it. Both remain part of the retained entry
    /// so hit detection and byte accounting stay correct.
    fn insert_with_cursor(
        &mut self,
        key: TableSessionKey,
        input: TableBrowseInput,
        cursor: Option<Vec<PrimaryKeyValueInput>>,
        next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
        page: Arc<TablePageRecord>,
    ) -> usize {
        self.insert_with_cursor_and_sorts(key, input, cursor, next_primary_key, Vec::new(), page)
    }

    /// Multi-sort counterpart of [`Self::insert_with_cursor`].
    fn insert_with_cursor_and_sorts(
        &mut self,
        key: TableSessionKey,
        input: TableBrowseInput,
        cursor: Option<Vec<PrimaryKeyValueInput>>,
        next_primary_key: Option<Vec<PrimaryKeyValueInput>>,
        extra_sorts: Vec<TableSortInput>,
        page: Arc<TablePageRecord>,
    ) -> usize {
        self.remove(&key);
        let byte_count = estimate_table_session_bytes(&key, &input, &page)
            .saturating_add(estimate_continuation_bytes(
                cursor.as_deref(),
                next_primary_key.as_deref(),
            ))
            .saturating_add(estimate_extra_sorts_bytes(&extra_sorts));
        if byte_count > TABLE_SESSION_CACHE_MAX_BYTES {
            return 0;
        }
        let mut evictions = 0;
        while self.stored_bytes.saturating_add(byte_count) > TABLE_SESSION_CACHE_MAX_BYTES {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.remove(&victim);
            evictions += 1;
        }
        let last_used = self.next_usage();
        self.entries.insert(
            key,
            TableSessionEntry {
                input,
                cursor,
                next_primary_key,
                extra_sorts,
                page,
                byte_count,
                last_used,
            },
        );
        self.stored_bytes = self.stored_bytes.saturating_add(byte_count);
        evictions
    }

    fn remove(&mut self, key: &TableSessionKey) {
        if let Some(entry) = self.entries.remove(key) {
            self.stored_bytes = self.stored_bytes.saturating_sub(entry.byte_count);
        }
    }

    fn remove_session(&mut self, session_id: &str) {
        let keys = self
            .entries
            .keys()
            .filter(|key| key.session_id == session_id)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(&key);
        }
    }

    fn remove_table(&mut self, profile_id: &str, database: &str, table: &str) {
        let keys = self
            .entries
            .keys()
            .filter(|key| {
                key.profile_id == profile_id && key.database == database && key.table == table
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(&key);
        }
    }

    /// Drops retained snapshots for named tables in one database. Used after a
    /// successful write whose statement certainly names a single table, so
    /// unrelated open grids keep their snapshots and filters.
    fn remove_tables(&mut self, profile_id: &str, database: &str, tables: &[String]) {
        let keys = self
            .entries
            .keys()
            .filter(|key| {
                key.profile_id == profile_id
                    && key.database == database
                    && tables.iter().any(|table| table == &key.table)
            })
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(&key);
        }
    }

    /// Drops every retained snapshot for one database. Runs after a
    /// successful ad-hoc write, which may have changed any table in the
    /// database without naming it in a parseable way.
    fn remove_database(&mut self, profile_id: &str, database: &str) {
        let keys = self
            .entries
            .keys()
            .filter(|key| key.profile_id == profile_id && key.database == database)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(&key);
        }
    }

    fn remove_profile(&mut self, profile_id: &str) {
        let keys = self
            .entries
            .keys()
            .filter(|key| key.profile_id == profile_id)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            self.remove(&key);
        }
    }

    fn next_usage(&mut self) -> u64 {
        self.usage_counter = self.usage_counter.wrapping_add(1);
        self.usage_counter
    }
}

fn estimate_table_session_bytes(
    key: &TableSessionKey,
    input: &TableBrowseInput,
    page: &TablePageRecord,
) -> usize {
    let string_bytes = |value: &str| value.len().saturating_add(32);
    let mut bytes = 1_024usize
        .saturating_add(string_bytes(&key.session_id))
        .saturating_add(string_bytes(&key.profile_id))
        .saturating_add(string_bytes(&key.database))
        .saturating_add(string_bytes(&key.table));
    for chunk in &page.column_chunks {
        bytes = bytes
            .saturating_add(chunk.null_bitmap.len())
            .saturating_add(chunk.truncated_bitmap.len());
        bytes = bytes.saturating_add(
            chunk
                .null_bitmap
                .iter()
                .map(|byte| byte.count_ones() as usize)
                .sum::<usize>()
                .saturating_mul(16),
        );
        match chunk.kind {
            ColumnKind::Null => {}
            ColumnKind::Boolean
            | ColumnKind::SignedInteger
            | ColumnKind::UnsignedInteger
            | ColumnKind::FloatingPoint => {
                bytes = bytes.saturating_add(chunk.int64_values.len().saturating_mul(24));
                bytes = bytes.saturating_add(chunk.float64_values.len().saturating_mul(24));
            }
            ColumnKind::Decimal
            | ColumnKind::Text
            | ColumnKind::Date
            | ColumnKind::DateTime
            | ColumnKind::Time
            | ColumnKind::Json => {
                for value in &chunk.string_values {
                    bytes = bytes.saturating_add(string_bytes(value));
                }
            }
            ColumnKind::Bytes => {
                for value in &chunk.binary_values {
                    bytes = bytes.saturating_add(value.len().saturating_add(32));
                }
            }
        }
    }
    if let Some(columns) = &page.columns {
        for column in columns {
            bytes = bytes
                .saturating_add(string_bytes(&column.name))
                .saturating_add(string_bytes(&column.data_type))
                .saturating_add(string_bytes(&column.column_key));
        }
    }
    for filter in &input.filters {
        bytes = bytes
            .saturating_add(string_bytes(&filter.column))
            .saturating_add(filter.value.as_deref().map_or(32, string_bytes))
            .saturating_add(filter.second_value.as_deref().map_or(32, string_bytes));
    }
    if let Some(sort) = &input.sort {
        bytes = bytes.saturating_add(string_bytes(&sort.column));
    }
    bytes
}

/// Bytes charged for the Rust-only ordered secondary sort keys held in a
/// retained session. Empty for every legacy caller, so existing byte
/// accounting — and therefore cache eviction behavior — stays unchanged.
fn estimate_extra_sorts_bytes(extra_sorts: &[TableSortInput]) -> usize {
    extra_sorts.iter().fold(0, |bytes, sort| {
        bytes.saturating_add(sort.column.len().saturating_add(32))
    })
}

/// Extra bytes retained for a keyset continuation cursor and the cursor a
/// cached page hands back. Kept separate from `estimate_table_session_bytes`
/// so ordinary OFFSET sessions account for exactly what they did before.
fn estimate_continuation_bytes(
    cursor: Option<&[PrimaryKeyValueInput]>,
    next_primary_key: Option<&[PrimaryKeyValueInput]>,
) -> usize {
    let measure = |values: Option<&[PrimaryKeyValueInput]>| -> usize {
        values.map_or(0, |values| {
            values.iter().fold(64, |bytes, value| {
                bytes
                    .saturating_add(value.column.len().saturating_add(32))
                    .saturating_add(value.value.len().saturating_add(32))
            })
        })
    };
    measure(cursor).saturating_add(measure(next_primary_key))
}

#[uniffi::export]
#[allow(clippy::missing_errors_doc, clippy::needless_pass_by_value)]
impl ExplorerEngine {
    /// Opens the private `SQLite` state store at `state_path`.
    #[uniffi::constructor]
    pub fn open(state_path: String) -> Result<Arc<Self>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                catch_export_panic(
                    std::panic::AssertUnwindSafe(|| {
                        initialize_unified_logging();
                        let started = Instant::now();
                        if state_path.trim().is_empty() {
                            tracing::error!(
                                event = "engine_open",
                                phase = "end",
                                outcome = "failure",
                                elapsed_ms = elapsed_ms(started),
                                error_kind = "invalid_profile"
                            );
                            return Err(ExplorerError::InvalidProfile);
                        }
                        tracing::info!(event = "engine_open", phase = "start");
                        tracing::info!(event = "persistence_open", phase = "start");
                        let Ok(store) = PersistentStore::open_file(Path::new(&state_path)) else {
                            tracing::error!(
                                event = "persistence_open",
                                phase = "end",
                                outcome = "failure",
                                elapsed_ms = elapsed_ms(started),
                                error_kind = "persistence"
                            );
                            tracing::error!(
                                event = "engine_open",
                                phase = "end",
                                outcome = "failure",
                                elapsed_ms = elapsed_ms(started),
                                error_kind = "persistence"
                            );
                            return Err(ExplorerError::Persistence);
                        };
                        tracing::info!(
                            event = "persistence_open",
                            phase = "end",
                            outcome = "success",
                            elapsed_ms = elapsed_ms(started)
                        );
                        let Ok(schema_version) = store.schema_version() else {
                            tracing::error!(
                                event = "persistence_migration",
                                phase = "end",
                                outcome = "failure",
                                elapsed_ms = elapsed_ms(started),
                                error_kind = "persistence"
                            );
                            tracing::error!(
                                event = "engine_open",
                                phase = "end",
                                outcome = "failure",
                                elapsed_ms = elapsed_ms(started),
                                error_kind = "persistence"
                            );
                            return Err(ExplorerError::Persistence);
                        };
                        tracing::info!(
                            event = "persistence_migration",
                            phase = "end",
                            outcome = "success",
                            elapsed_ms = elapsed_ms(started),
                            schema_version
                        );
                        let runtime = build_engine_runtime(started)?;
                        let engine = Arc::new(Self {
                            store: Mutex::new(store),
                            diagnostics: Arc::new(DiagnosticsRecorder::new()),
                            explorers: Mutex::new(PoolMemo::default()),
                            table_sessions: Mutex::new(TableSessionCache::default()),
                            query_continuations: Arc::new(
                                query_continuation::QueryContinuationStore::new(),
                            ),
                            query_run_connection_ids: Arc::new(Mutex::new(HashMap::new())),
                            usage_buffer: Mutex::new(VecDeque::new()),
                            usage_flush_failures: AtomicU64::new(0),
                            usage_dropped: AtomicU64::new(0),
                            profile_name_memo: Mutex::new(HashMap::new()),
                            schema_memo: Mutex::new(SchemaMemo::default()),
                            table_catalog_memo: Mutex::new(TableCatalogMemo::default()),
                            schema_generation: AtomicU64::new(0),
                            completion_memo: Mutex::new(CompletionMemo::default()),
                            pool_epoch: AtomicU64::new(0),
                            runtime,
                        });
                        tracing::info!(
                            event = "engine_open",
                            phase = "end",
                            outcome = "success",
                            elapsed_ms = elapsed_ms(started),
                            schema_version
                        );
                        Ok(engine)
                    }),
                    ExplorerError::Initialization,
                )
            }),
            ExplorerError::Initialization,
        )
    }

    /// Enables or disables memory-only session diagnostics. Disabled mode is
    /// the default for every engine launch.
    pub fn diagnostics_set_enabled(&self, enabled: bool) {
        self.diagnostics.set_enabled(enabled);
    }

    /// Returns one bounded diagnostics batch containing newest events and
    /// aggregate query/cache/latency statistics.
    pub fn diagnostics_snapshot(&self, limit: u32) -> DiagnosticsSnapshotRecord {
        diagnostics_snapshot_record(self.diagnostics.snapshot(limit as usize))
    }

    /// Clears all retained diagnostics and aggregate counters.
    pub fn diagnostics_clear(&self) {
        self.diagnostics.clear();
    }

    /// Lists the saved profiles without their credentials.
    pub fn list_profiles(&self) -> Result<Vec<ConnectionProfileRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .connection_profiles()
                    .list()
                    .map_err(|_| ExplorerError::Persistence)
                    .map(|profiles| profiles.iter().map(profile_record).collect())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Reads one durable, non-secret application setting.
    ///
    /// Settings back small product preferences and the bounded tab-restore
    /// snapshot. Values never include credentials or database contents.
    pub fn read_app_setting(&self, key: String) -> Result<Option<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_app_setting(&key, None)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .read(&SettingKey::new(key))
                    .map(|value| value.map(|value| value.as_str().to_owned()))
                    .map_err(|_| ExplorerError::Persistence)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Writes one durable, non-secret application setting.
    ///
    /// Callers batch writes off the UI path; this method itself stays a single
    /// short synchronous `SQLite` upsert on the engine executor. Buffered
    /// usage events flush here first, piggybacking the existing debounced
    /// saver so logging adds no FFI round trip of its own.
    pub fn write_app_setting(&self, key: String, value: String) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_app_setting(&key, Some(&value))?;
                self.flush_usage_buffer();
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .write(&SettingKey::new(key), &SettingValue::new(value))
                    .map_err(|_| ExplorerError::Persistence)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Reads the durable connect timeout override in seconds, or `None` when
    /// unset (the connector then applies its own default).
    pub fn read_connect_timeout_secs(&self) -> Result<Option<u32>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .read_connect_timeout_secs()
                    .map_err(|_| ExplorerError::InvalidConnectionTimeout)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Writes the durable connect timeout override in seconds.
    ///
    /// # Errors
    /// Returns [`ExplorerError::InvalidConnectionTimeout`] when `seconds` is
    /// outside 1-600.
    pub fn write_connect_timeout_secs(&self, seconds: u32) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .write_connect_timeout_secs(seconds)
                    .map_err(|_| ExplorerError::InvalidConnectionTimeout)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Reads the durable page/general query timeout override in seconds, or
    /// `None` when unset (the connector then applies its own default).
    pub fn read_query_timeout_secs(&self) -> Result<Option<u32>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .read_query_timeout_secs()
                    .map_err(|_| ExplorerError::InvalidConnectionTimeout)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Writes the durable page/general query timeout override in seconds.
    ///
    /// # Errors
    /// Returns [`ExplorerError::InvalidConnectionTimeout`] when `seconds` is
    /// outside 1-600.
    pub fn write_query_timeout_secs(&self, seconds: u32) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .settings()
                    .write_query_timeout_secs(seconds)
                    .map_err(|_| ExplorerError::InvalidConnectionTimeout)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Records one session-restore summary (tab count plus restore duration).
    /// Called once per restore completion from a fire-and-forget task, never
    /// on the browse or startup-first-paint path. The event buffers in memory
    /// and flushes with the debounced saver.
    pub fn record_session_summary(
        &self,
        tab_count: u32,
        duration_ms: u64,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                if tab_count > 64 || duration_ms > 3_600_000 {
                    return Err(ExplorerError::InvalidProfile);
                }
                tracing::info!(
                    event = "usage_session_summary",
                    phase = "end",
                    outcome = "success",
                    tab_count,
                    duration_ms
                );
                let observed = now_unix_seconds();
                let mut event = UsageEvent::minimal(observed, UsageEventKind::SessionSummary);
                event.tab_count = Some(tab_count);
                event.duration_ms = Some(duration_ms);
                self.buffer_usage(BufferedUsageEvent {
                    event,
                    profile_id: None,
                });
                Ok(())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Enforces usage retention (90 days and 20 MiB, oldest first) after
    /// flushing any buffered events. Runs only from the once-per-launch
    /// idle-only cleanup task, never synchronously at startup and never on
    /// the query path. Logs one fixed-field line with the outcome.
    pub fn cleanup_usage_events(&self) -> Result<UsageCleanupRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                self.flush_usage_buffer();
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let stats = store
                    .usage_events()
                    .enforce_retention(now_unix_seconds())
                    .map_err(|_| ExplorerError::Persistence)?;
                let record = UsageCleanupRecord {
                    rows_deleted: stats.deleted_by_age.saturating_add(stats.deleted_by_size),
                    bytes_reclaimed_estimate: stats.bytes_reclaimed_estimate,
                };
                tracing::info!(
                    event = "usage_cleanup",
                    phase = "end",
                    outcome = "success",
                    elapsed_ms = elapsed_ms(started),
                    rows_deleted = record.rows_deleted,
                    bytes_reclaimed_estimate = record.bytes_reclaimed_estimate
                );
                Ok(record)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Saves a profile and its cleartext local-prototype credential atomically.
    pub fn save_profile(
        &self,
        input: ConnectionProfileInput,
    ) -> Result<ConnectionProfileRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let profile = profile_from_input(&input)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let password = if input.replace_saved_password {
                    CleartextCredential::new(input.password)
                } else {
                    store
                        .credentials()
                        .read(&CredentialProfileId::new(&input.id))
                        .map_err(|_| ExplorerError::Persistence)?
                        .ok_or(ExplorerError::ProfileNotFound)?
                        .credential()
                        .clone()
                };
                store
                    .connection_profiles()
                    .save(&profile, &password)
                    .map_err(|_| ExplorerError::Persistence)?;
                store
                    .table_schema_cache()
                    .invalidate_profile(profile.id())
                    .map_err(|_| ExplorerError::Persistence)?;
                store
                    .database_catalog_cache()
                    .invalidate_profile(profile.id())
                    .map_err(|_| ExplorerError::Persistence)?;
                store
                    .table_catalog_cache()
                    .invalidate_profile(profile.id())
                    .map_err(|_| ExplorerError::Persistence)?;
                // The epoch bump shares the store critical section with the profile
                // write so a concurrent pool build reads either the old profile with
                // the old epoch or the new profile with the new epoch — never a mix.
                self.pool_epoch.fetch_add(1, Ordering::AcqRel);
                drop(store);
                self.invalidate_explorer(profile.id().as_str())?;
                Ok(profile_record(&profile))
            }),
            ExplorerError::Initialization,
        )
    }

    /// Moves one profile between folders. The credential, transport settings,
    /// access mode and cached explorer state are deliberately untouched.
    ///
    /// # Errors
    /// Returns `ExplorerError::InvalidProfile` for an invalid ID or folder and
    /// `ExplorerError::Persistence` when the store update fails.
    pub fn set_profile_folder(
        &self,
        profile_id: String,
        folder: Option<String>,
    ) -> Result<bool, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                if let Some(folder) = folder.as_deref() {
                    if folder.is_empty()
                        || folder.len() > 128
                        || folder.contains('\0')
                        || folder.trim() != folder
                    {
                        return Err(ExplorerError::InvalidProfile);
                    }
                }
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                store
                    .connection_profiles()
                    .set_folder(&ConnectionProfileId::new(profile_id), folder.as_deref())
                    .map_err(|_| ExplorerError::Persistence)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Deletes a profile and its credential atomically.
    pub fn delete_profile(&self, profile_id: String) -> Result<bool, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let deleted = store
                    .connection_profiles()
                    .delete(&ConnectionProfileId::new(&profile_id))
                    .map_err(|_| ExplorerError::Persistence)?;
                self.pool_epoch.fetch_add(1, Ordering::AcqRel);
                drop(store);
                self.invalidate_explorer(&profile_id)?;
                Ok(deleted)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Tests a profile with a bounded `MySQL` connection operation.
    pub fn test_profile(&self, profile_id: String) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let default_database = self.default_database_for_profile(&profile_id)?;
                let default_database_present = default_database.is_some();
                let started = Instant::now();
                tracing::info!(
                    event = "connection_test",
                    phase = "start",
                    source = "saved",
                    default_database_present
                );
                let result = self.runtime.block_on(async {
                    explorer
                        .test_connection()
                        .await
                        .map_err(|error| map_connection_error(&error))?;
                    if let Some(database) = default_database {
                        if explorer
                            .resolve_database(&database)
                            .await
                            .map_err(|error| map_connector_error(&error))?
                            .is_none()
                        {
                            return Err(ExplorerError::Explorer);
                        }
                    }
                    Ok(())
                });
                log_connection_test_result(&result, started, "saved");
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Tests a draft profile without writing it to persistent state.
    pub fn test_connection(&self, input: ConnectionProfileInput) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let profile = profile_from_input(&input)?;
                let started = Instant::now();
                let default_database_present = profile.default_database().is_some();
                tracing::info!(
                    event = "connection_test",
                    phase = "start",
                    source = "input",
                    default_database_present
                );
                let (password, connect_timeout_secs, query_timeout_secs) = {
                    let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                    let password = if input.replace_saved_password {
                        input.password
                    } else {
                        store
                            .credentials()
                            .read(&CredentialProfileId::new(&input.id))
                            .map_err(|_| ExplorerError::Persistence)?
                            .ok_or(ExplorerError::ProfileNotFound)?
                            .credential()
                            .expose()
                            .to_owned()
                    };
                    let connect_timeout_secs =
                        store.settings().read_connect_timeout_secs().unwrap_or(None);
                    let query_timeout_secs =
                        store.settings().read_query_timeout_secs().unwrap_or(None);
                    (password, connect_timeout_secs, query_timeout_secs)
                };
                let target = ProfileTarget::resolve(
                    &profile,
                    password,
                    connect_timeout_secs,
                    query_timeout_secs,
                )?;
                let result = self.runtime.block_on(async {
                    let explorer = open_pool_explorer(target, Arc::clone(&self.diagnostics))
                        .await
                        .map_err(|error| map_connection_error(&error))?;
                    verify_profile_connection(&explorer, profile.default_database()).await
                });
                log_connection_test_result(&result, started, "input");
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Searches a bounded database catalog without persisting the result.
    pub fn search_databases(
        &self,
        profile_id: String,
        search: Option<String>,
    ) -> Result<Vec<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                self.runtime.block_on(async {
                    explorer
                        .list_databases(search.as_deref(), MAX_LIST_RESULTS)
                        .await
                        .map(|page| page.items.into_iter().map(|name| name.0).collect())
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Searches a bounded database catalog and reports whether it was truncated.
    ///
    /// Serves the durable per-profile database catalog cache when present and
    /// `refresh` is `false`, filtering the cached full catalog locally. On a
    /// cache miss or an explicit `refresh`, fetches the full unfiltered
    /// catalog live, writes it through to the cache, then applies the same
    /// filter.
    pub fn search_database_catalog(
        &self,
        profile_id: String,
        search: Option<String>,
        refresh: bool,
    ) -> Result<DatabaseCatalogRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "database_catalog", phase = "start");
                let result = (|| {
                    validate_profile_id(&profile_id)?;
                    let full_catalog = if refresh {
                        self.diagnostics.record_signal(
                            "database_catalog_cache",
                            None,
                            None,
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                        self.fetch_and_cache_database_catalog(&profile_id)?
                    } else if let Some(cached) = self.read_cached_database_catalog(&profile_id)? {
                        self.diagnostics.record_signal(
                            "database_catalog_cache",
                            None,
                            None,
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                                rows: Some(cached.databases.len() as u64),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                        cached
                    } else {
                        self.diagnostics.record_signal(
                            "database_catalog_cache",
                            None,
                            None,
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                        self.fetch_and_cache_database_catalog(&profile_id)?
                    };
                    Ok(filter_database_catalog(&full_catalog, search.as_deref()))
                })();
                log_database_catalog_result(&result, started);
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Resolves one exact database independently of bounded catalog results.
    pub fn resolve_database(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<Option<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                self.runtime.block_on(async {
                    explorer
                        .resolve_database(&database)
                        .await
                        .map(|resolved| resolved.map(|name| name.0))
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Lists the at-most-five durable, non-secret database selections for one
    /// saved profile. This is navigation preference only, never catalog data.
    pub fn recent_databases(&self, profile_id: String) -> Result<Vec<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "recent_databases", phase = "start");
                validate_profile_id(&profile_id)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                if store
                    .connection_profiles()
                    .read(&ConnectionProfileId::new(&profile_id))
                    .map_err(|_| ExplorerError::Persistence)?
                    .is_none()
                {
                    tracing::error!(
                        event = "recent_databases",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = "profile_not_found"
                    );
                    return Err(ExplorerError::ProfileNotFound);
                }
                let result = store
                    .recent_databases()
                    .list(&ConnectionProfileId::new(profile_id))
                    .map_err(|_| ExplorerError::Persistence);
                match &result {
                    Ok(databases) => tracing::info!(
                        event = "recent_databases",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started),
                        count = databases.len()
                    ),
                    Err(error) => tracing::error!(
                        event = "recent_databases",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Records one selected database in a saved profile's durable MRU.
    ///
    /// The value is validated and never logged. No catalog metadata, tables,
    /// rows, or table workspace state cross this boundary or enter `SQLite`.
    pub fn record_recent_database(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                validate_database_name(&database)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let profile_id = ConnectionProfileId::new(profile_id);
                if store
                    .connection_profiles()
                    .read(&profile_id)
                    .map_err(|_| ExplorerError::Persistence)?
                    .is_none()
                {
                    return Err(ExplorerError::ProfileNotFound);
                }
                store
                    .recent_databases()
                    .record(&profile_id, &database)
                    .map_err(|_| ExplorerError::Persistence)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Lists the at-most-ten durable quick-connect destinations globally,
    /// newest first. No profile or database names are written to logs.
    pub fn recent_quick_connects(&self) -> Result<Vec<RecentQuickConnectRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "recent_quick_connects", phase = "start");
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let result = store
                    .recent_quick_connects()
                    .list()
                    .map(|destinations| {
                        destinations
                            .into_iter()
                            .map(recent_quick_connect_record)
                            .collect::<Vec<_>>()
                    })
                    .map_err(|_| ExplorerError::Persistence);
                match &result {
                    Ok(destinations) => tracing::info!(
                        event = "recent_quick_connects",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started),
                        count = destinations.len()
                    ),
                    Err(error) => tracing::error!(
                        event = "recent_quick_connects",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Records a quick-connect destination in the global durable MRU.
    /// Recording the same profile/database pair promotes it and replaces its
    /// saved table name.
    pub fn record_recent_quick_connect(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "record_recent_quick_connect", phase = "start");
                let result = (|| {
                    validate_profile_id(&profile_id)?;
                    validate_database_name(&database)?;
                    validate_table_name(&table)?;
                    let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                    let profile_id = ConnectionProfileId::new(profile_id);
                    if store
                        .connection_profiles()
                        .read(&profile_id)
                        .map_err(|_| ExplorerError::Persistence)?
                        .is_none()
                    {
                        return Err(ExplorerError::ProfileNotFound);
                    }
                    store
                        .recent_quick_connects()
                        .record(&profile_id, &database, &table)
                        .map_err(|_| ExplorerError::Persistence)
                })();
                match &result {
                    Ok(()) => tracing::info!(
                        event = "record_recent_quick_connect",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started)
                    ),
                    Err(error) => tracing::error!(
                        event = "record_recent_quick_connect",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Lists the at-most-fifty durable visited-table destinations globally,
    /// newest first. No profile, database, or table names are written to logs.
    pub fn recent_visited_tables(&self) -> Result<Vec<RecentVisitedTableRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "recent_visited_tables", phase = "start");
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                let result = store
                    .recent_visited_tables()
                    .list()
                    .map(|destinations| {
                        destinations
                            .into_iter()
                            .map(recent_visited_table_record)
                            .collect::<Vec<_>>()
                    })
                    .map_err(|_| ExplorerError::Persistence);
                match &result {
                    Ok(destinations) => tracing::info!(
                        event = "recent_visited_tables",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started),
                        count = destinations.len()
                    ),
                    Err(error) => tracing::error!(
                        event = "recent_visited_tables",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Records a visited table in the global durable LRU. Recording the same
    /// profile/database/table triple promotes it; only the fifty newest
    /// distinct triples survive.
    pub fn record_recent_visited_table(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "record_recent_visited_table", phase = "start");
                let result = (|| {
                    validate_profile_id(&profile_id)?;
                    validate_database_name(&database)?;
                    validate_table_name(&table)?;
                    let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                    let profile_id = ConnectionProfileId::new(profile_id);
                    if store
                        .connection_profiles()
                        .read(&profile_id)
                        .map_err(|_| ExplorerError::Persistence)?
                        .is_none()
                    {
                        return Err(ExplorerError::ProfileNotFound);
                    }
                    store
                        .recent_visited_tables()
                        .record(&profile_id, &database, &table)
                        .map_err(|_| ExplorerError::Persistence)
                })();
                match &result {
                    Ok(()) => tracing::info!(
                        event = "record_recent_visited_table",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started)
                    ),
                    Err(error) => tracing::error!(
                        event = "record_recent_visited_table",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Loads the durable last-used filters and sort saved for one table.
    ///
    /// Navigation preference only: no catalog metadata, rows, or credentials
    /// cross this boundary and stored values are never logged.
    pub fn read_table_browse_preference(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<Option<TableBrowsePreferenceRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "table_browse_preference_read", phase = "start");
                validate_profile_id(&profile_id)?;
                validate_database_name(&database)?;
                validate_table_name(&table)?;
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                if store
                    .connection_profiles()
                    .read(&ConnectionProfileId::new(&profile_id))
                    .map_err(|_| ExplorerError::Persistence)?
                    .is_none()
                {
                    return Err(ExplorerError::ProfileNotFound);
                }
                let result = store
                    .table_browse_preferences()
                    .load(&ConnectionProfileId::new(profile_id), &database, &table)
                    .map_err(|_| ExplorerError::Persistence)
                    .map(|preference| preference.as_ref().map(table_browse_preference_record));
                match &result {
                    Ok(preference) => tracing::info!(
                        event = "table_browse_preference_read",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started),
                        present = preference.is_some()
                    ),
                    Err(error) => tracing::error!(
                        event = "table_browse_preference_read",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Replaces the durable last-used filters and sort for one table.
    pub fn save_table_browse_preference(
        &self,
        profile_id: String,
        database: String,
        table: String,
        preference: TableBrowsePreferenceRecord,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "table_browse_preference_save", phase = "start");
                validate_profile_id(&profile_id)?;
                validate_database_name(&database)?;
                validate_table_name(&table)?;
                let filters: Vec<TableFilter> = preference
                    .filters
                    .into_iter()
                    .map(table_filter_from_input)
                    .collect();
                let sort = preference.sort.map(table_sort_from_input);
                let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
                if store
                    .connection_profiles()
                    .read(&ConnectionProfileId::new(&profile_id))
                    .map_err(|_| ExplorerError::Persistence)?
                    .is_none()
                {
                    return Err(ExplorerError::ProfileNotFound);
                }
                let result = store
                    .table_browse_preferences()
                    .save(
                        &ConnectionProfileId::new(profile_id),
                        &database,
                        &table,
                        &filters,
                        sort.as_ref(),
                    )
                    .map_err(|_| ExplorerError::Persistence);
                match &result {
                    Ok(()) => tracing::info!(
                        event = "table_browse_preference_save",
                        phase = "end",
                        outcome = "success",
                        elapsed_ms = elapsed_ms(started),
                        count = filters.len()
                    ),
                    Err(error) => tracing::error!(
                        event = "table_browse_preference_save",
                        phase = "end",
                        outcome = "failure",
                        elapsed_ms = elapsed_ms(started),
                        error_kind = explorer_error_kind(error)
                    ),
                }
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Lists a bounded table catalog without persisting the result.
    pub fn list_tables(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<Vec<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                self.runtime.block_on(async {
                    explorer
                        .list_tables(&database)
                        .await
                        .map(|page| page.items.into_iter().map(|name| name.0).collect())
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Lists a bounded table catalog and reports whether it was truncated.
    ///
    /// Serves the durable per-database table catalog cache when present and
    /// `refresh` is `false`. On a cache miss or an explicit `refresh`,
    /// fetches the full table list live and writes it through to the cache.
    pub fn table_catalog(
        &self,
        profile_id: String,
        database: String,
        refresh: bool,
    ) -> Result<TableCatalogRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                self.table_catalog_impl(profile_id, database, refresh, None)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Same as `table_catalog`, but lets one request reuse a store version it
    /// already captured. `None` keeps the original read-per-call behavior.
    fn table_catalog_impl(
        &self,
        profile_id: String,
        database: String,
        refresh: bool,
        data_version: Option<i64>,
    ) -> Result<TableCatalogRecord, ExplorerError> {
        let started = Instant::now();
        tracing::info!(event = "table_catalog", phase = "start");
        let result = (|| {
            validate_profile_id(&profile_id)?;
            let cached = if refresh {
                self.invalidate_cached_table_catalog(&profile_id, &database)?;
                self.invalidate_database_schema(&profile_id, &database)?;
                self.diagnostics.record_signal(
                    "table_catalog_cache",
                    Some(&database),
                    None,
                    ConnectorDiagnosticOutcome::Success,
                    ConnectorDiagnosticDetails {
                        cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                        ..ConnectorDiagnosticDetails::default()
                    },
                );
                Arc::new(self.fetch_and_cache_table_catalog(&profile_id, &database)?)
            } else if let Some(cached) = {
                let data_version = match data_version {
                    Some(version) => version,
                    None => self.current_data_version()?,
                };
                self.cached_table_catalog_with_version(&profile_id, &database, data_version)?
            } {
                self.diagnostics.record_signal(
                    "table_catalog_cache",
                    Some(&database),
                    None,
                    ConnectorDiagnosticOutcome::Success,
                    ConnectorDiagnosticDetails {
                        cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                        rows: Some(cached.tables.len() as u64),
                        ..ConnectorDiagnosticDetails::default()
                    },
                );
                cached
            } else {
                self.diagnostics.record_signal(
                    "table_catalog_cache",
                    Some(&database),
                    None,
                    ConnectorDiagnosticOutcome::Success,
                    ConnectorDiagnosticDetails {
                        cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                        ..ConnectorDiagnosticDetails::default()
                    },
                );
                let fetched = Arc::new(self.fetch_and_cache_table_catalog(&profile_id, &database)?);
                self.remember_table_catalog(
                    profile_id.clone(),
                    database.clone(),
                    Arc::clone(&fetched),
                )?;
                fetched
            };
            Ok(TableCatalogRecord {
                tables: cached.tables.clone(),
                has_more: cached.has_more,
            })
        })();
        log_table_catalog_result(&result, started);
        result
    }

    /// Describes columns for one table without loading row data.
    ///
    /// Serves the durable per-profile schema cache when present; on a miss,
    /// fetches fresh columns and populates the cache.
    pub fn describe_table(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<Vec<TableColumnRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                Ok(columns.iter().cloned().map(column_record).collect())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Fetches one bounded table metadata snapshot for the native overview.
    pub fn table_overview(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<TableOverviewRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let overview = self.runtime.block_on(async {
                    explorer
                        .table_overview(&database, &table)
                        .await
                        .map_err(|error| map_connector_error(&error))
                })?;
                self.write_cached_schema(
                    &profile_id,
                    &database,
                    &table,
                    &overview.columns,
                    Some(&overview.stats),
                    &overview.indexes,
                )?;
                {
                    let mut memo = self
                        .schema_memo
                        .lock()
                        .map_err(|_| ExplorerError::Initialization)?;
                    memo.remove(&(profile_id, database, table));
                }
                self.bump_schema_generation();
                Ok(table_overview_record(overview))
            }),
            ExplorerError::Initialization,
        )
    }

    /// Returns the server's exact bounded CREATE TABLE/VIEW definition.
    pub fn create_table_sql(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<String, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                self.runtime.block_on(async {
                    explorer
                        .create_table_sql(&database, &table)
                        .await
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Executes one validated, bounded ad-hoc statement and returns one
    /// bounded page of typed cells — a row page for queries, a single-cell
    /// status page (`OK, N rows affected …`) for writes and DDL. Which shapes
    /// may run is the profile's access-mode policy, enforced before any
    /// database work happens.
    pub fn execute_query(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<TablePageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                self.execute_query_tracked(profile_id, database, input, None)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Computes Tier-2 autocomplete suggestions for the SQL editor: keywords,
    /// tables from the active database catalog, and columns for the tables
    /// referenced by the statement text. `active_table` is the table the user is
    /// browsing, so its columns resolve even before the statement names a table.
    /// Column metadata resolves through the durable schema cache; unknown or
    /// unresolvable tables contribute no column suggestions instead of failing.
    pub fn complete_sql(
        &self,
        profile_id: String,
        database: String,
        sql_text: String,
        caret: u64,
        active_table: Option<String>,
    ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                // A schema generation captured before the reads fences the whole
                // candidate build: if it changes mid-flight the result is discarded and
                // recomputed, so table names and column metadata never come from
                // different schema versions.
                for _ in 0..2 {
                    let generation = self.schema_generation.load(Ordering::Acquire);
                    let data_version = self.current_data_version()?;
                    let cached = {
                        let memo = self
                            .completion_memo
                            .lock()
                            .map_err(|_| ExplorerError::Initialization)?;
                        memo.lookup(
                            &profile_id,
                            &database,
                            generation,
                            data_version,
                            &sql_text,
                            caret,
                            active_table.as_deref(),
                        )
                    };
                    if let Some(records) = cached {
                        return Ok((*records).clone());
                    }
                    let result = Arc::new(self.build_completion_candidates(
                        &profile_id,
                        &database,
                        &sql_text,
                        caret,
                        active_table.as_deref(),
                        data_version,
                    )?);
                    if self.schema_generation.load(Ordering::Acquire) == generation {
                        let mut memo = self
                            .completion_memo
                            .lock()
                            .map_err(|_| ExplorerError::Initialization)?;
                        if memo.entries.len() >= COMPLETION_MEMO_MAX_ENTRIES {
                            memo.entries.clear();
                        }
                        memo.entries.insert(
                            (profile_id.clone(), database.clone(), generation),
                            CompletionCacheEntry {
                                data_version,
                                sql_text: sql_text.clone(),
                                caret,
                                active_table: active_table.clone(),
                                result: Arc::clone(&result),
                            },
                        );
                        return Ok((*result).clone());
                    }
                    // The schema changed while candidates were built. Retry once with a
                    // fresh generation; the stale result is never cached or returned.
                }
                let data_version = self.current_data_version()?;
                self.build_completion_candidates(
                    &profile_id,
                    &database,
                    &sql_text,
                    caret,
                    active_table.as_deref(),
                    data_version,
                )
            }),
            ExplorerError::Initialization,
        )
    }

    /// Fetches one bounded offset page with an optional validated sort and filter.
    ///
    /// Columns come from the durable schema cache when present, skipping the
    /// `information_schema.columns` lookup for the row query entirely.
    pub fn browse_page(
        &self,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
        known_schema_generation: Option<u64>,
    ) -> Result<TablePageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let started = Instant::now();
                tracing::info!(event = "table_page", phase = "start");
                let result = self
                    .fetch_browse_page(&profile_id, &database, &table, input)
                    .map(|page| page_for_known_schema(page, known_schema_generation));
                log_table_page_result(&result, started);
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Fetches one page of complete row values for a complete-table export.
    ///
    /// This is deliberately not [`Self::browse_page`]: export values are whole,
    /// and pages advance by primary key rather than by row offset. Reusing the
    /// browse page silently truncated every value over 1 KB and could repeat or
    /// drop rows while the table was being written to. The export never enters
    /// the tab session cache, so it cannot disturb the page the grid shows.
    pub fn export_table_page(
        &self,
        profile_id: String,
        database: String,
        table: String,
        input: TableExportInput,
        known_schema_generation: Option<u64>,
    ) -> Result<TableExportPageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                let (explorer, pool_reused, connection_ms) =
                    self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                // A table with no primary key cannot be keyset-paged; the connector
                // reports that by returning no cursor, and the caller advances by row
                // count. A missing primary key is therefore not an error here.
                let primary_keys = self
                    .primary_keys_for_table(
                        &profile_id,
                        &database,
                        &table,
                        &explorer,
                        map_cell_update_error,
                    )
                    .ok()
                    .map(|keys| keys.as_ref().clone())
                    .unwrap_or_default();
                let request = export_request(input);
                self.runtime
                    .block_on(async {
                        explorer
                            .fetch_export_page_with_columns(
                                &database,
                                &table,
                                columns.as_slice(),
                                primary_keys.as_slice(),
                                &request,
                            )
                            .await
                            .map(|page| export_page_record(page, pool_reused, connection_ms))
                            .map_err(|error| map_export_error(&error))
                    })
                    .map(|record| export_page_for_known_schema(record, known_schema_generation))
            }),
            ExplorerError::Initialization,
        )
    }

    /// Estimates the rows the browse request's filters match, ignoring page
    /// size, offset, and sort.
    ///
    /// This is the estimate-first default behind the browse footer: it runs
    /// only the cheap optimizer `EXPLAIN`, never a measured `COUNT(*)`, so a
    /// huge table still answers quickly. The returned record always carries
    /// `is_exact = false`. Callers treat any error as "no count available"
    /// and keep the displayed page.
    pub fn estimate_table_rows(
        &self,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
    ) -> Result<TableRowCountRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let request = browse_request(input);
                self.runtime.block_on(async {
                    explorer
                        .estimate_rows(&database, &table, columns.as_slice(), &request)
                        .await
                        .map(|count| TableRowCountRecord {
                            value: count.value,
                            is_exact: count.is_exact,
                        })
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Counts the rows the browse request's filters match, ignoring page size,
    /// offset, and sort.
    ///
    /// This is the on-demand exact path behind the footer's "Get exact count"
    /// action: cheap sets are measured with `COUNT(*)`, while sets the
    /// optimizer estimates above its row limit still answer with an estimate
    /// (`is_exact = false`) instead of a multi-second scan. Callers treat any
    /// error as "no count available" and keep the displayed page.
    pub fn count_table_rows(
        &self,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
    ) -> Result<TableRowCountRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let request = browse_request(input);
                self.runtime.block_on(async {
                    explorer
                        .count_rows(&database, &table, columns.as_slice(), &request)
                        .await
                        .map(|count| TableRowCountRecord {
                            value: count.value,
                            is_exact: count.is_exact,
                        })
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Renders the exact bounded browse query for the already-loaded schema.
    /// This is pure and does not contact `MySQL`; it exists for the user's
    /// explicit "Copy SQL" action.
    pub fn render_browse_sql(
        &self,
        database: String,
        table: String,
        columns: Vec<TableColumnRecord>,
        input: TableBrowseInput,
    ) -> Result<String, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let columns: Vec<ColumnDescription> = columns
                    .into_iter()
                    .map(column_description_from_record)
                    .collect();
                render_page_sql(&database, &table, &columns, &browse_request(input))
                    .map_err(|error| map_connector_error(&error))
            }),
            ExplorerError::Initialization,
        )
    }

    /// Fetches or restores one table page inside a tab-scoped process cache.
    ///
    /// The cache stores only the latest successful request and page for each
    /// `session + profile + database + table` key. A non-refresh call reuses it
    /// only when the requested browse controls are unchanged. An explicit
    /// refresh always bypasses and replaces the cached page.
    #[allow(clippy::too_many_arguments)]
    pub fn browse_page_in_session(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
        refresh: bool,
        known_schema_generation: Option<u64>,
    ) -> Result<TablePageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                let key = TableSessionKey {
                    session_id,
                    profile_id: profile_id.clone(),
                    database: database.clone(),
                    table: table.clone(),
                };
                let (matching_page, prior) = {
                    let mut cache = self
                        .table_sessions
                        .lock()
                        .map_err(|_| ExplorerError::Initialization)?;
                    if refresh {
                        (None, cache.prior_input(&key))
                    } else {
                        cache.matching_page_with_prior(&key, &input)
                    }
                };
                if !refresh {
                    let cache_started = Instant::now();
                    if let Some(page) = matching_page {
                        self.record_browse_hit(
                            &profile_id,
                            &database,
                            &table,
                            &input,
                            page.as_ref(),
                            cache_started,
                        );
                        return Ok(shared_page_for_known_schema(page, known_schema_generation));
                    }
                    self.diagnostics.record_signal(
                        "table_page_cache",
                        Some(&database),
                        Some(&table),
                        ConnectorDiagnosticOutcome::Success,
                        ConnectorDiagnosticDetails {
                            cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                            ..ConnectorDiagnosticDetails::default()
                        },
                    );
                }

                let started = Instant::now();
                tracing::info!(event = "table_page", phase = "start");
                let fetched = self.fetch_browse_page(&profile_id, &database, &table, input.clone());
                let result = fetched.and_then(|record| {
                    let shared = Arc::new(record);
                    // Estimate outside the session lock so the per-cell walk never
                    // blocks other tabs from restoring their retained pages.
                    let byte_count = estimate_table_session_bytes(&key, &input, &shared);
                    let evictions = self
                        .table_sessions
                        .lock()
                        .map_err(|_| ExplorerError::Initialization)?
                        .insert_with_estimated_bytes(
                            key,
                            input.clone(),
                            Arc::clone(&shared),
                            byte_count,
                        );
                    self.record_browse_miss(
                        &profile_id,
                        &database,
                        &table,
                        &input,
                        refresh,
                        prior.as_ref(),
                        &shared,
                        elapsed_ms_u64(started),
                    );
                    if evictions > 0 {
                        self.diagnostics.record_signal(
                            "table_page_cache",
                            Some(&database),
                            Some(&table),
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                    }
                    Ok(shared)
                });
                let result =
                    result.map(|page| shared_page_for_known_schema(page, known_schema_generation));
                log_table_page_result(&result, started);
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Rust-only multi-column server sort for a retained OFFSET browse session.
    ///
    /// `extra_sorts` are validated secondary keys appended after `input.sort`,
    /// in priority order. They participate in the retained-session cache
    /// identity, the byte accounting, and the page fetch. Nothing here touches
    /// the durable browse preference: secondary keys are process-lifetime UI
    /// state owned by the caller. The exported `UniFFI` surface is unchanged.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn browse_page_in_session_with_sorts(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
        extra_sorts: Vec<TableSortInput>,
        refresh: bool,
        known_schema_generation: Option<u64>,
    ) -> Result<TablePageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                let key = TableSessionKey {
                    session_id,
                    profile_id: profile_id.clone(),
                    database: database.clone(),
                    table: table.clone(),
                };
                let (matching_page, prior) = {
                    let mut cache = self
                        .table_sessions
                        .lock()
                        .map_err(|_| ExplorerError::Initialization)?;
                    if refresh {
                        (None, cache.prior_input(&key))
                    } else {
                        cache.matching_page_with_prior_and_sorts(&key, &input, &extra_sorts)
                    }
                };
                if !refresh {
                    let cache_started = Instant::now();
                    if let Some(page) = matching_page {
                        tracing::debug!(
                            event = "table_page_cache",
                            outcome = "hit",
                            keyset = false,
                            multi_sort = true,
                            elapsed_us = elapsed_us(cache_started),
                            cells = page.row_count.saturating_mul(page.column_count)
                        );
                        self.diagnostics.record_signal(
                            "table_page_cache",
                            Some(&database),
                            Some(&table),
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                                rows: Some(u64::from(page.row_count)),
                                columns: Some(u64::from(page.column_count)),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                        self.buffer_usage(Self::browse_usage_event(
                            &profile_id,
                            &database,
                            &table,
                            &input,
                            false,
                            true,
                            page.effective_sort.as_ref(),
                            None,
                            Some(elapsed_ms_u64(cache_started)),
                        ));
                        return Ok(shared_page_for_known_schema(page, known_schema_generation));
                    }
                    self.diagnostics.record_signal(
                        "table_page_cache",
                        Some(&database),
                        Some(&table),
                        ConnectorDiagnosticOutcome::Success,
                        ConnectorDiagnosticDetails {
                            cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                            ..ConnectorDiagnosticDetails::default()
                        },
                    );
                }

                let started = Instant::now();
                tracing::info!(event = "table_page", phase = "start", multi_sort = true);
                let fetched = self.fetch_browse_page_with_sorts(
                    &profile_id,
                    &database,
                    &table,
                    input.clone(),
                    &extra_sorts,
                );
                let result = fetched.and_then(|record| {
                    let shared = Arc::new(record);
                    let byte_count = estimate_table_session_bytes(&key, &input, &shared)
                        .saturating_add(estimate_extra_sorts_bytes(&extra_sorts));
                    let evictions = self
                        .table_sessions
                        .lock()
                        .map_err(|_| ExplorerError::Initialization)?
                        .insert_with_estimated_bytes_and_sorts(
                            key,
                            input.clone(),
                            extra_sorts,
                            Arc::clone(&shared),
                            byte_count,
                        );
                    self.record_browse_miss(
                        &profile_id,
                        &database,
                        &table,
                        &input,
                        refresh,
                        prior.as_ref(),
                        &shared,
                        elapsed_ms_u64(started),
                    );
                    if evictions > 0 {
                        self.diagnostics.record_signal(
                            "table_page_cache",
                            Some(&database),
                            Some(&table),
                            ConnectorDiagnosticOutcome::Success,
                            ConnectorDiagnosticDetails {
                                cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                                ..ConnectorDiagnosticDetails::default()
                            },
                        );
                    }
                    Ok(shared)
                });
                let result =
                    result.map(|page| shared_page_for_known_schema(page, known_schema_generation));
                log_table_page_result(&result, started);
                result
            }),
            ExplorerError::Initialization,
        )
    }

    /// Restores the latest successful browse request and page for one table in
    /// one tab without contacting the database.
    pub fn restore_table_session(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<Option<TableBrowseSessionRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                let key = TableSessionKey {
                    session_id,
                    profile_id: profile_id.clone(),
                    database: database.clone(),
                    table: table.clone(),
                };
                let restore_started = Instant::now();
                let shared = self
                    .table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)
                    .map(|mut cache| cache.restore_shared(&key))?;
                let restored = shared.map(|(input, page)| TableBrowseSessionRecord {
                    input,
                    page: unwrap_or_clone_arc(page),
                });
                let observed = now_unix_seconds();
                let mut event = UsageEvent::minimal(observed, UsageEventKind::SessionRestore);
                event.cache_hit = Some(restored.is_some());
                event.duration_ms = Some(elapsed_ms_u64(restore_started));
                event.database_name = Some(database);
                event.table_name = Some(table);
                self.buffer_usage(BufferedUsageEvent {
                    event,
                    profile_id: Some(profile_id),
                });
                Ok(restored)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Reports whether the session cache already holds a page for this exact
    /// browse request, returning its schema generation without cloning or
    /// transferring the page. Lets a caller that retains an identical snapshot
    /// skip the FFI page transfer entirely.
    pub fn probe_table_session(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
    ) -> Result<Option<u64>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                let key = TableSessionKey {
                    session_id,
                    profile_id: profile_id.clone(),
                    database: database.clone(),
                    table: table.clone(),
                };
                let probed = self
                    .table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)
                    .map(|cache| cache.probe(&key, &input))?;
                let observed = now_unix_seconds();
                let mut event = UsageEvent::minimal(observed, UsageEventKind::SessionProbe);
                event.cache_hit = Some(probed.is_some());
                event.database_name = Some(database);
                event.table_name = Some(table);
                self.buffer_usage(BufferedUsageEvent {
                    event,
                    profile_id: Some(profile_id),
                });
                Ok(probed)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Releases every process-only table snapshot owned by one UI tab.
    pub fn clear_table_session(&self, session_id: String) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                self.table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)?
                    .remove_session(&session_id);
                Ok(())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Compatibility convenience for the first unfiltered page.
    ///
    /// Columns come from the durable schema cache when present, skipping the
    /// `information_schema.columns` lookup for the row query entirely.
    pub fn browse_first_page(
        &self,
        profile_id: String,
        database: String,
        table: String,
        row_limit: u32,
    ) -> Result<TablePageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, pool_reused, connection_ms) =
                    self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let request = TableBrowseRequest {
                    offset: 0,
                    page_size: row_limit,
                    sort: None,
                    filters: Vec::new(),
                    default_sort: None,
                };
                self.runtime.block_on(async {
                    explorer
                        .fetch_page_with_columns(&database, &table, columns.as_slice(), &request)
                        .await
                        .map(|page| table_page_record(page, pool_reused, connection_ms))
                        .map_err(|error| map_connector_error(&error))
                })
            }),
            ExplorerError::Initialization,
        )
    }

    /// Forces a fresh column fetch for one table, invalidating and
    /// repopulating its durable schema-cache entry, and returns the fresh
    /// columns. Backs an explicit user-facing "refresh schema" action.
    pub fn refresh_table_schema(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<Vec<TableColumnRecord>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                self.invalidate_cached_columns(&profile_id, &database, &table)?;
                self.table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)?
                    .remove_table(&profile_id, &database, &table);
                let columns = self.runtime.block_on(async {
                    explorer
                        .describe_table(&database, &table)
                        .await
                        .map_err(|error| map_connector_error(&error))
                })?;
                self.write_cached_schema(&profile_id, &database, &table, &columns, None, &[])?;
                Ok(columns.into_iter().map(column_record).collect())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Updates one cell and invalidates only the matching tab/table snapshot
    /// after the database confirms the write succeeded.
    pub fn update_cell(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: CellUpdateInput,
    ) -> Result<(), ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                validate_profile_id(&profile_id)?;
                if self.profile_access_mode(&profile_id)? == AccessMode::ReadOnly {
                    return Err(ExplorerError::ReadOnly);
                }
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self.primary_keys_for_table(
                    &profile_id,
                    &database,
                    &table,
                    &explorer,
                    map_cell_update_error,
                )?;
                let request = cell_update_request(input);
                self.runtime.block_on(async {
                    explorer
                        .update_cell_with_columns(
                            &database,
                            &table,
                            columns.as_slice(),
                            primary_keys.as_slice(),
                            &request,
                        )
                        .await
                        .map_err(|error| map_cell_update_error(&error))
                })?;
                self.table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)?
                    .remove_table(&profile_id, &database, &table);
                Ok(())
            }),
            ExplorerError::Initialization,
        )
    }

    /// Loads one complete cell value on demand. Browse pages intentionally
    /// contain only bounded previews, so this path is used only by the focused
    /// value inspector and never by the grid renderer.
    pub fn read_cell(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: CellReadInput,
    ) -> Result<Option<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                validate_profile_id(&profile_id)?;
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self.primary_keys_for_table(
                    &profile_id,
                    &database,
                    &table,
                    &explorer,
                    map_cell_update_error,
                )?;
                let request = cell_read_request(input);
                let value = self.runtime.block_on(async {
                    explorer
                        .read_cell_with_columns(
                            &database,
                            &table,
                            columns.as_slice(),
                            primary_keys.as_slice(),
                            &request,
                        )
                        .await
                        .map_err(|error| map_cell_update_error(&error))
                })?;
                let observed = now_unix_seconds();
                let mut event = UsageEvent::minimal(observed, UsageEventKind::InspectorOpen);
                event.database_name = Some(database);
                event.table_name = Some(table);
                self.buffer_usage(BufferedUsageEvent {
                    event,
                    profile_id: Some(profile_id),
                });
                Ok(value)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Deletes one or more rows identified by their complete primary-key
    /// values. Returns the number of rows actually deleted.
    pub fn delete_rows(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<u64, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                validate_profile_id(&profile_id)?;
                if self.profile_access_mode(&profile_id)? == AccessMode::ReadOnly {
                    return Err(ExplorerError::ReadOnly);
                }
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self.primary_keys_for_table(
                    &profile_id,
                    &database,
                    &table,
                    &explorer,
                    map_row_delete_error,
                )?;
                let request = row_delete_request(input);
                let deleted = self.runtime.block_on(async {
                    explorer
                        .delete_rows_with_columns(
                            &database,
                            &table,
                            columns.as_slice(),
                            primary_keys.as_slice(),
                            &request,
                        )
                        .await
                        .map_err(|error| map_row_delete_error(&error))
                })?;
                self.table_sessions
                    .lock()
                    .map_err(|_| ExplorerError::Initialization)?
                    .remove_table(&profile_id, &database, &table);
                Ok(deleted)
            }),
            ExplorerError::Initialization,
        )
    }

    /// Renders the exact UPDATE `update_cell` would execute, with safely
    /// quoted literals, for the confirmation sheet. Read-only profiles are
    /// rejected just like the write itself.
    pub fn preview_cell_update(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: CellUpdateInput,
    ) -> Result<String, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                validate_profile_id(&profile_id)?;
                if self.profile_access_mode(&profile_id)? == AccessMode::ReadOnly {
                    return Err(ExplorerError::ReadOnly);
                }
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self.primary_keys_for_table(
                    &profile_id,
                    &database,
                    &table,
                    &explorer,
                    map_cell_update_error,
                )?;
                let request = cell_update_request(input);
                match &explorer {
                    ProfileExplorer::D1(_) => d1_connector::preview_cell_update_sql(
                        &table,
                        columns.as_slice(),
                        primary_keys.as_slice(),
                        &request,
                    ),
                    ProfileExplorer::MySql(_) => preview_cell_update_sql(
                        &database,
                        &table,
                        columns.as_slice(),
                        primary_keys.as_slice(),
                        &request,
                    ),
                }
                .map_err(|error| map_cell_update_error(&error))
            }),
            ExplorerError::Initialization,
        )
    }

    /// Renders the exact per-row DELETE statements `delete_rows` would
    /// execute, in order, with safely quoted literals.
    pub fn preview_row_delete(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<Vec<String>, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_session_id(&session_id)?;
                validate_profile_id(&profile_id)?;
                if self.profile_access_mode(&profile_id)? == AccessMode::ReadOnly {
                    return Err(ExplorerError::ReadOnly);
                }
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self.primary_keys_for_table(
                    &profile_id,
                    &database,
                    &table,
                    &explorer,
                    map_row_delete_error,
                )?;
                let request = row_delete_request(input);
                match &explorer {
                    ProfileExplorer::D1(_) => d1_connector::preview_row_delete_sql(
                        &table,
                        columns.as_slice(),
                        primary_keys.as_slice(),
                        &request,
                    ),
                    ProfileExplorer::MySql(_) => preview_row_delete_sql(
                        &database,
                        &table,
                        columns.as_slice(),
                        primary_keys.as_slice(),
                        &request,
                    ),
                }
                .map_err(|error| map_row_delete_error(&error))
            }),
            ExplorerError::Initialization,
        )
    }
}

/// Rust-only guard holding the one connection pinned for a complete-table
/// export. Deliberately not a `UniFFI` record: only the Rune export worker uses
/// it, so the Swift ABI is untouched.
pub struct ExportSnapshot {
    inner: my_dbms_connectors::ExportSnapshotSession,
}

/// Rust-only transaction-snapshot export entry points. Outside every
/// `#[uniffi::export] impl`; the Swift ABI and the ordinary `export_table_page`
/// path are unchanged.
impl ExplorerEngine {
    /// Pins one read-only connection and starts a single consistent read view.
    /// `Ok(None)` means the server cannot provide one and the caller should
    /// continue with the ordinary per-page export.
    ///
    /// # Errors
    ///
    /// Returns a profile, connection, or explorer error when the pinned
    /// connection cannot be acquired; an unsupported snapshot is `Ok(None)`.
    // Owned id is part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn begin_export_snapshot(
        &self,
        profile_id: String,
    ) -> Result<Option<ExportSnapshot>, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        let ProfileExplorer::MySql(mysql) = explorer else {
            return Ok(None);
        };
        let inner = self
            .runtime
            .block_on(mysql.begin_export_snapshot())
            .map_err(|error| map_export_error(&error))?;
        Ok(inner.map(|inner| ExportSnapshot { inner }))
    }

    /// Fetches one whole-row export page on the connection pinned by `snapshot`.
    ///
    /// # Errors
    ///
    /// Returns the same profile, metadata, and connector errors as the ordinary
    /// `export_table_page` path.
    // Owned inputs are part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
    pub fn export_table_page_in_snapshot(
        &self,
        snapshot: &mut ExportSnapshot,
        profile_id: String,
        database: String,
        table: String,
        input: TableExportInput,
        known_schema_generation: Option<u64>,
    ) -> Result<TableExportPageRecord, ExplorerError> {
        catch_export_panic(
            std::panic::AssertUnwindSafe(|| {
                validate_profile_id(&profile_id)?;
                let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
                let ProfileExplorer::MySql(mysql) = &explorer else {
                    return Err(ExplorerError::Explorer);
                };
                let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
                let primary_keys = self
                    .primary_keys_for_table(
                        &profile_id,
                        &database,
                        &table,
                        &explorer,
                        map_cell_update_error,
                    )
                    .ok()
                    .map(|keys| keys.as_ref().clone())
                    .unwrap_or_default();
                let request = export_request(input);
                self.runtime
                    .block_on(async {
                        mysql
                            .fetch_export_page_in_snapshot(
                                &mut snapshot.inner,
                                &database,
                                &table,
                                columns.as_slice(),
                                primary_keys.as_slice(),
                                &request,
                            )
                            .await
                            .map(|page| export_page_record(page, false, 0))
                            .map_err(|error| map_export_error(&error))
                    })
                    .map(|record| export_page_for_known_schema(record, known_schema_generation))
            }),
            ExplorerError::Initialization,
        )
    }
}

/// Rust-only optimistic-concurrency cell write. This is intentionally outside
/// the `#[uniffi::export] impl ExplorerEngine` block: it is called only by the
/// Rune app, and neither the Swift ABI nor the exported `update_cell` path is
/// changed.
impl ExplorerEngine {
    /// Locks and re-reads the target row in one transaction with the write.
    /// `loaded_value` is the value captured when the page opened; a changed
    /// server value yields a typed conflict and no write unless the caller
    /// explicitly passes `overwrite = true`. A `D1` connection returns
    /// [`GuardedCellWriteOutcome::GuardUnsupported`] and writes nothing.
    ///
    /// # Errors
    ///
    /// Returns a validation, read-only, profile, cell-update, or connector error
    /// when the request is invalid or the write cannot be committed.
    // Owned inputs are part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value, clippy::too_many_arguments)]
    pub fn update_cell_guarded(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: CellUpdateInput,
        loaded_value: Option<String>,
        overwrite: bool,
    ) -> Result<GuardedCellWriteOutcome, ExplorerError> {
        validate_session_id(&session_id)?;
        validate_profile_id(&profile_id)?;
        if self.profile_access_mode(&profile_id)? == AccessMode::ReadOnly {
            return Err(ExplorerError::ReadOnly);
        }
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        let columns = self.columns_for_table(&profile_id, &database, &table, &explorer)?;
        let primary_keys = self.primary_keys_for_table(
            &profile_id,
            &database,
            &table,
            &explorer,
            map_cell_update_error,
        )?;
        let request = cell_update_request(input);
        let outcome = match &explorer {
            ProfileExplorer::MySql(mysql) => self
                .runtime
                .block_on(mysql.update_cell_guarded_with_columns(
                    &database,
                    &table,
                    columns.as_slice(),
                    primary_keys.as_slice(),
                    &request,
                    loaded_value.as_deref(),
                    overwrite,
                ))
                .map(GuardedCellWriteOutcome::from),
            ProfileExplorer::D1(_) => {
                // D1 has no row locks or transaction-scoped compare; report the
                // missing guarantee honestly instead of implying a check ran
                // or silently writing without one.
                Ok::<_, my_dbms_connectors::ConnectorError>(
                    GuardedCellWriteOutcome::GuardUnsupported,
                )
            }
        }
        .map_err(|error| map_cell_update_error(&error))?;
        if outcome == GuardedCellWriteOutcome::Written {
            self.table_sessions
                .lock()
                .map_err(|_| ExplorerError::Initialization)?
                .remove_table(&profile_id, &database, &table);
        }
        Ok(outcome)
    }
}

/// Rust-only SQL continuation entry points. These are intentionally outside the
/// `#[uniffi::export] impl ExplorerEngine` block: the Swift ABI is untouched and
/// only the Rune console calls them.
impl ExplorerEngine {
    /// Execute once, buffer a bounded row snapshot, and return the first display
    /// page plus a guard for later pages. Statement validation, access mode, and
    /// single-statement policy are the exact same connector path as
    /// [`Self::execute_query`]; only the number of buffered rows differs.
    ///
    /// # Errors
    ///
    /// Returns the same statement, access-mode, profile, and connector errors as
    /// [`Self::execute_query`].
    pub fn execute_query_continuation(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        self.execute_query_continuation_tracked(profile_id, database, input, None)
    }

    /// Rust-only cancellable counterpart of `execute_query_continuation`, used
    /// by the Rune SQL console. `run_token` is the query controller's
    /// `generation`; the captured connection id is mapped to that run only
    /// while this query is in flight, so a later Stop click cannot target a
    /// connection another query has since reused. Exported types are unchanged.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::execute_query_continuation`].
    pub fn execute_query_continuation_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: u64,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        self.execute_query_continuation_tracked(profile_id, database, input, Some(run_token))
    }

    /// Core implementation returning the typed first-page outcome. Kept
    /// private so the legacy and detailed entry points share one execution path.
    fn execute_query_continuation_outcome(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: Option<u64>,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let sql_for_usage = if USAGE_LOG_RAW_SQL {
            Some(truncate_to(&input.sql, 8192))
        } else {
            None
        };
        let invalidation = plan_write_invalidation(&input.sql);
        let may_write = !matches!(invalidation, WriteInvalidation::NotAWrite);
        let failed_ddl_metadata = if may_write {
            plan_failed_statement_metadata_invalidation(&input.sql)
        } else {
            WriteInvalidation::NotAWrite
        };
        let display_row_limit = input.row_limit;
        let fetch_cap = if may_write {
            display_row_limit
        } else {
            MAX_QUERY_CONTINUATION_ROWS.min(display_row_limit.saturating_mul(8).max(500))
        };
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(&profile_id)?;
        let request = QueryRequest {
            sql: input.sql,
            row_limit: display_row_limit,
        };
        let registered =
            run_token.and_then(|token| self.register_query_run_connection_id(&profile_id, token));
        let slot = registered.as_ref().map(|(slot, _)| Arc::clone(slot));
        let page = match self.runtime.block_on(async {
            explorer
                .execute_query_with_connection_id(&database, &request, fetch_cap, slot.as_ref())
                .await
                .map_err(|error| map_query_error(&error))
        }) {
            Ok(page) => page,
            Err(error) => {
                if !matches!(failed_ddl_metadata, WriteInvalidation::NotAWrite) {
                    // Keep the statement error primary; the metadata-only
                    // invalidation still completes before it is returned.
                    let _ = self.invalidate_failed_ddl_metadata(
                        &profile_id,
                        &database,
                        &failed_ddl_metadata,
                    );
                }
                return Err(error);
            }
        };
        let _run_id_guard = registered.map(|(_, guard)| guard);
        match invalidation {
            WriteInvalidation::NotAWrite => {}
            WriteInvalidation::Tables(tables) => {
                self.invalidate_write_tables(&profile_id, &database, &tables)?;
            }
            WriteInvalidation::WholeDatabase => {
                self.invalidate_database_scope(&profile_id, &database)?;
            }
        }
        let observed = now_unix_seconds();
        let mut event = UsageEvent::minimal(observed, UsageEventKind::QueryRun);
        event.database_name = Some(database);
        event.sql_text = sql_for_usage;
        self.buffer_usage(BufferedUsageEvent {
            event,
            profile_id: Some(profile_id),
        });

        if may_write {
            return Ok(QueryContinuationStartOutcome::SinglePage {
                page: table_page_record(page, pool_reused, connection_ms),
            });
        }
        let store = Arc::clone(&self.query_continuations);
        match store.start_detailed(page, display_row_limit, connection_ms, pool_reused) {
            ContinuationStartOutcome::SinglePage { page } => {
                Ok(QueryContinuationStartOutcome::SinglePage { page })
            }
            ContinuationStartOutcome::Buffered { id, page } => {
                Ok(QueryContinuationStartOutcome::Started {
                    page,
                    guard: QueryContinuationGuard::new(store, id),
                })
            }
            ContinuationStartOutcome::EvictedLiveTab {
                id,
                page,
                evicted_id,
            } => Ok(QueryContinuationStartOutcome::EvictedLiveTab {
                page,
                guard: QueryContinuationGuard::new(store, id),
                evicted_id,
            }),
        }
    }

    /// Legacy shape used by existing callers: the typed eviction detail is
    /// intentionally discarded here so behavior is unchanged.
    fn execute_query_continuation_tracked(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: Option<u64>,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        match self.execute_query_continuation_outcome(profile_id, database, input, run_token)? {
            QueryContinuationStartOutcome::SinglePage { page } => {
                Ok(QueryContinuationStart { page, guard: None })
            }
            QueryContinuationStartOutcome::Started { page, guard }
            | QueryContinuationStartOutcome::EvictedLiveTab { page, guard, .. } => {
                Ok(QueryContinuationStart {
                    page,
                    guard: Some(guard),
                })
            }
        }
    }

    /// Typed counterpart of [`Self::execute_query_continuation`] for the Rune
    /// console. Reports a sacrificed live tab so the app can prompt a rerun.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::execute_query_continuation`].
    pub fn execute_query_continuation_detailed(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        self.execute_query_continuation_outcome(profile_id, database, input, None)
    }

    /// Typed, cancellable counterpart of [`Self::execute_query_continuation_with_run_token`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::execute_query_continuation`].
    pub fn execute_query_continuation_detailed_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: u64,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        self.execute_query_continuation_outcome(profile_id, database, input, Some(run_token))
    }

    /// Return the accumulated snapshot through the next page boundary. An
    /// unknown, released, or timed-out continuation is a stale request.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` when the continuation id is unknown, released, or
    /// expired.
    pub fn fetch_query_more(
        &self,
        continuation_id: u64,
        loaded_rows: u64,
    ) -> Result<TablePageRecord, ExplorerError> {
        self.query_continuations
            .fetch_more(continuation_id, loaded_rows)
            .ok_or(ExplorerError::InvalidQuery)
    }

    /// Typed counterpart of [`Self::fetch_query_more`] for the Rune console.
    /// Distinguishes an expired buffer, an unknown token, and a live tab whose
    /// buffer was sacrificed, so each can get an accurate UI message.
    pub fn fetch_query_more_detailed(
        &self,
        continuation_id: u64,
        loaded_rows: u64,
    ) -> ContinuationFetchOutcome {
        self.query_continuations
            .fetch_more_detailed(continuation_id, loaded_rows)
    }

    /// Explain one already-validated statement into a bounded typed plan tree.
    ///
    /// This is Rust-only (outside the `#[uniffi::export] impl`); the Swift ABI is
    /// untouched. The prefix, validation, access-mode policy, and bounded query
    /// path are the exact same connector path as `execute_query`. A request for
    /// ANALYZE on a statement the policy does not classify as a read is refused
    /// before any database work, regardless of the profile's access mode.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` for a disallowed statement or a profile, connector,
    /// or query-decode error when the plan cannot be produced.
    // Owned inputs are part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn execute_explain(
        &self,
        profile_id: String,
        database: String,
        sql: String,
        analyze: bool,
    ) -> Result<ExplainPlan, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let prefixed =
            build_explain_sql(&sql, analyze).map_err(|()| ExplorerError::InvalidQuery)?;
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        let page = self.runtime.block_on(async {
            let sql = if let (true, ProfileExplorer::MySql(explorer)) = (analyze, &explorer) {
                let version = explorer.server_version().await;
                explain::build_explain_sql_with_version(&sql, true, version.as_ref())
                    .map_err(|_| ExplorerError::InvalidQuery)?
            } else {
                prefixed
            };
            let request = QueryRequest { sql, row_limit: 1 };
            explorer
                .execute_query(&database, &request)
                .await
                .map_err(|error| map_query_error(&error))
        })?;
        explain::plan_from_page(&page, analyze)
    }
}

/// Rust-only connection lifecycle and server-side cancellation entry points.
/// Intentionally outside every `#[uniffi::export] impl`: the Swift ABI is
/// unchanged and only explicit user actions in the Rune app call these.
impl ExplorerEngine {
    /// Explicit Reconnect: drops this profile's cached pool and rebuilds it
    /// from the profile as currently saved.
    ///
    /// The epoch is bumped while the store lock is held, so a pool build whose
    /// configuration was read before this action can never publish afterwards:
    /// the existing pool generation fence rejects it. The rebuild re-reads the
    /// saved profile, including its access mode, so a reconnect can never widen
    /// a read-only profile. Reconnect opens a connection eagerly; on failure no
    /// pool is retained and the next ordinary operation rebuilds from config.
    ///
    /// # Errors
    ///
    /// Returns a profile or connection error when the profile cannot be read
    /// or no connection can be re-established.
    // Owned id is part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn reconnect_profile(&self, profile_id: String) -> Result<(), ExplorerError> {
        validate_profile_id(&profile_id)?;
        {
            let _store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
            self.pool_epoch.fetch_add(1, Ordering::AcqRel);
        }
        self.explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove(&profile_id);
        self.explorer_for_profile(&profile_id)?;
        Ok(())
    }

    /// Registers one in-flight run and returns its private capture slot plus
    /// the guard that removes the mapping when the run finishes. The slot is
    /// empty until the connector captures the connection id, which happens
    /// before the statement executes; a Stop click during the query can read
    /// it. The map is a bounded process-lifetime cache, never persisted.
    fn register_query_run_connection_id(
        &self,
        profile_id: &str,
        run_token: u64,
    ) -> Option<(QueryConnectionSlot, QueryRunConnectionGuard)> {
        let key = (profile_id.to_owned(), run_token);
        let slot = Arc::new(Mutex::new(None));
        {
            let mut map = self.query_run_connection_ids.lock().ok()?;
            // Never drop other in-flight runs to make room. A new key at the
            // cap gets an unregistered slot, so its Stop click falls back to
            // the legacy last-captured-id path while existing runs keep theirs.
            // Re-registering the same key is always allowed and replaces only
            // that run's slot.
            if map.len() < MAX_TRACKED_QUERY_RUNS || map.contains_key(&key) {
                map.insert(key.clone(), Arc::clone(&slot));
            }
        }
        let guard = QueryRunConnectionGuard {
            map: Arc::clone(&self.query_run_connection_ids),
            key,
            slot: Arc::clone(&slot),
        };
        Some((slot, guard))
    }

    /// Shared implementation for the plain ad-hoc query path. When `run_token`
    /// is present, the per-call connection id is mapped to that run for exactly
    /// the in-flight window; the guard removes it on every completion path.
    fn execute_query_tracked(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: Option<u64>,
    ) -> Result<TablePageRecord, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let sql_for_usage = if USAGE_LOG_RAW_SQL {
            Some(truncate_to(&input.sql, 8192))
        } else {
            None
        };
        let invalidation = plan_write_invalidation(&input.sql);
        let may_write = !matches!(invalidation, WriteInvalidation::NotAWrite);
        let failed_ddl_metadata = if may_write {
            plan_failed_statement_metadata_invalidation(&input.sql)
        } else {
            WriteInvalidation::NotAWrite
        };
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(&profile_id)?;
        let request = QueryRequest {
            sql: input.sql,
            row_limit: input.row_limit,
        };
        // Register the slot BEFORE the query starts: the connector writes the
        // captured id into it while the statement is still running, which is
        // when the app's Stop action needs to resolve it. The guard removes the
        // mapping on every completion path, including errors and cancellation.
        let registered =
            run_token.and_then(|token| self.register_query_run_connection_id(&profile_id, token));
        let slot = registered.as_ref().map(|(slot, _)| Arc::clone(slot));
        let page = match self.runtime.block_on(async {
            explorer
                .execute_query_with_connection_id(
                    &database,
                    &request,
                    request.row_limit,
                    slot.as_ref(),
                )
                .await
                .map(|page| table_page_record(page, pool_reused, connection_ms))
                .map_err(|error| map_query_error(&error))
        }) {
            Ok(page) => page,
            Err(error) => {
                if !matches!(failed_ddl_metadata, WriteInvalidation::NotAWrite) {
                    // Keep the statement error primary; the metadata-only
                    // invalidation still completes before it is returned.
                    let _ = self.invalidate_failed_ddl_metadata(
                        &profile_id,
                        &database,
                        &failed_ddl_metadata,
                    );
                }
                return Err(error);
            }
        };
        let _run_id_guard = registered.map(|(_, guard)| guard);
        match invalidation {
            WriteInvalidation::NotAWrite => {}
            WriteInvalidation::Tables(tables) => {
                self.invalidate_write_tables(&profile_id, &database, &tables)?;
            }
            WriteInvalidation::WholeDatabase => {
                self.invalidate_database_scope(&profile_id, &database)?;
            }
        }
        let observed = now_unix_seconds();
        let mut event = UsageEvent::minimal(observed, UsageEventKind::QueryRun);
        event.database_name = Some(database);
        event.sql_text = sql_for_usage;
        self.buffer_usage(BufferedUsageEvent {
            event,
            profile_id: Some(profile_id),
        });
        Ok(page)
    }

    /// Rust-only: the cancellable counterpart of `execute_query`. Pass the
    /// query controller's `generation` for this run so a later Stop click can
    /// resolve exactly this query's connection via
    /// [`Self::mysql_connection_id_for_run`]. Exported signatures are unchanged.
    ///
    /// # Errors
    ///
    /// Returns the same statement, access-mode, profile, and connector errors as
    /// [`Self::execute_query`].
    pub fn execute_query_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: u64,
    ) -> Result<TablePageRecord, ExplorerError> {
        self.execute_query_tracked(profile_id, database, input, Some(run_token))
    }

    /// Returns the server connection id of the query currently in flight for a
    /// specific app-owned run token, for use with [`Self::cancel_mysql_query`].
    ///
    /// The token is the query controller's `generation`, which the app already
    /// carries on the request and passes to the Stop action. The mapping is
    /// created only while that exact query runs (the id comes from a per-call
    /// sink on the pooled connection that executed it) and is removed when the
    /// query completes. A later query — including EXPLAIN or a different tab —
    /// cannot overwrite it: distinct tokens map to distinct ids, and a completed
    /// run's id is gone before the pool can reuse that connection. This is the
    /// precise fix for the last-writer-wins race; no exported type changed.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` for a D1 profile, an unknown profile, a token with
    /// no in-flight tracked query, or a query whose id could not be captured.
    pub fn mysql_connection_id_for_run(
        &self,
        profile_id: String,
        run_token: u64,
    ) -> Result<u64, ExplorerError> {
        validate_profile_id(&profile_id)?;
        if !matches!(self.profile_target(&profile_id)?, ProfileTarget::MySql(_)) {
            return Err(ExplorerError::InvalidQuery);
        }
        let slot = self
            .query_run_connection_ids
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(&(profile_id, run_token))
            .map(Arc::clone)
            .ok_or(ExplorerError::InvalidQuery)?;
        let captured = slot
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .ok_or(ExplorerError::InvalidQuery);
        captured
    }

    /// Resolves the connection id for one in-flight run and issues `KILL QUERY`
    /// in a single engine call.
    ///
    /// This closes the resolve-then-kill time-of-check/time-of-use window: the
    /// run's slot is cloned out under the map lock and kept alive for the whole
    /// KILL round-trip, and the mapping is re-verified immediately before the
    /// command is sent. If the run completed in between (its guard removed the
    /// mapping) or another run replaced the slot, the potentially reused id is
    /// never sent to the server and [`MysqlCancelOutcome::AlreadyFinished`] is
    /// returned instead. Callers should use this instead of pairing
    /// [`Self::mysql_connection_id_for_run`] with [`Self::cancel_mysql_query`].
    ///
    /// An unknown or already-completed token is reported as
    /// [`MysqlCancelOutcome::AlreadyFinished`]: there is no in-flight query to
    /// kill, and falling back to a stale id is never safe.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` for a D1 profile, an unknown profile, or a query
    /// whose id could not be captured; a connection/operation error when the
    /// command cannot run.
    // Owned id is part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn cancel_mysql_query_for_run(
        &self,
        profile_id: String,
        run_token: u64,
    ) -> Result<MysqlCancelOutcome, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let target = self.profile_target(&profile_id)?;
        let config = match target {
            ProfileTarget::MySql(config) => config,
            ProfileTarget::D1 { .. } => return Err(ExplorerError::InvalidQuery),
        };
        let Some(slot) = self
            .query_run_connection_ids
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(&(profile_id.clone(), run_token))
            .map(Arc::clone)
        else {
            return Ok(MysqlCancelOutcome::AlreadyFinished);
        };
        let connection_id = *slot
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .as_ref()
            .ok_or(ExplorerError::InvalidQuery)?;
        self.cancel_mysql_query_for_resolved_run(
            &profile_id,
            run_token,
            &config,
            &slot,
            connection_id,
        )
    }

    /// Issues KILL only while `slot` is still the run's registered mapping.
    /// `slot` remains alive in the caller for the duration of this call, so a
    /// completing run cannot recycle its identity mid-kill; a removed or
    /// replaced mapping is reported as already finished.
    fn cancel_mysql_query_for_resolved_run(
        &self,
        profile_id: &str,
        run_token: u64,
        config: &ConnectionConfig,
        slot: &QueryConnectionSlot,
        connection_id: u64,
    ) -> Result<MysqlCancelOutcome, ExplorerError> {
        let still_current = self
            .query_run_connection_ids
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(&(profile_id.to_owned(), run_token))
            .is_some_and(|current| Arc::ptr_eq(current, slot));
        if !still_current {
            return Ok(MysqlCancelOutcome::AlreadyFinished);
        }
        self.runtime
            .block_on(my_dbms_connectors::cancel_mysql_query(
                config,
                connection_id,
            ))
            .map_err(|error| map_query_error(&error))
    }

    /// Legacy, per-profile last captured id, kept for existing callers.
    ///
    /// Prefer [`Self::mysql_connection_id_for_run`]: this older method is a
    /// best-effort, last-writer-wins snapshot and can be overwritten by a later
    /// query (including EXPLAIN or another tab) before a Stop click reads it.
    /// The id is captured on the exact pooled connection that ran the query; it
    /// is never placed in an exported record, so the Swift ABI is unchanged.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` for a D1 profile, an unknown profile, or a `MySQL`
    /// profile whose ad-hoc query id has not been captured yet.
    // Owned id is part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn mysql_connection_id(&self, profile_id: String) -> Result<u64, ExplorerError> {
        validate_profile_id(&profile_id)?;
        if !matches!(self.profile_target(&profile_id)?, ProfileTarget::MySql(_)) {
            return Err(ExplorerError::InvalidQuery);
        }
        let epoch = self.pool_epoch.load(Ordering::Acquire);
        let captured = self
            .explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(&profile_id, epoch)
            .and_then(|explorer| explorer.last_mysql_query_connection_id());
        captured.ok_or(ExplorerError::InvalidQuery)
    }

    /// Cancels one tracked `MySQL` query with a server-side `KILL QUERY` on a
    /// separate short-lived connection built from the profile's exact config.
    ///
    /// The caller must supply the bounded server connection id of the running
    /// query. This is never automatic: the Rune app decides when to expose the
    /// action, and hides it after [`MysqlCancelOutcome::PermissionDenied`].
    /// The existing client-side timeout and Esc-cancel remain in place.
    ///
    /// # Errors
    ///
    /// Returns `InvalidQuery` for an out-of-range connection id or a non-MySQL
    /// profile, and a connection/operation error when the command cannot run.
    // Owned id is part of the Rust-only ABI consumed by the Rune app.
    #[allow(clippy::needless_pass_by_value)]
    pub fn cancel_mysql_query(
        &self,
        profile_id: String,
        connection_id: u64,
    ) -> Result<MysqlCancelOutcome, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let target = self.profile_target(&profile_id)?;
        let config = match target {
            ProfileTarget::MySql(config) => config,
            ProfileTarget::D1 { .. } => return Err(ExplorerError::InvalidQuery),
        };
        self.runtime
            .block_on(my_dbms_connectors::cancel_mysql_query(
                &config,
                connection_id,
            ))
            .map_err(|error| map_query_error(&error))
    }
}

/// How one successful ad-hoc statement invalidates browse state. Kept as a
/// pure decision so the conservative fallback is unit-testable without a DB.
#[derive(Debug, Eq, PartialEq)]
enum WriteInvalidation {
    NotAWrite,
    Tables(Vec<String>),
    WholeDatabase,
}

fn plan_write_invalidation(sql: &str) -> WriteInvalidation {
    if !my_dbms_connectors::query_may_write(sql) {
        return WriteInvalidation::NotAWrite;
    }
    match my_dbms_connectors::write_touched_tables(sql) {
        Some(tables) => WriteInvalidation::Tables(tables),
        None => WriteInvalidation::WholeDatabase,
    }
}

/// Metadata-only invalidation plan for a statement that failed. Only DDL is
/// relevant: a failed or partially applied DDL can leave stale schema/PK
/// memos, but retained page snapshots must survive. `COMMIT`/`ROLLBACK` are
/// not DDL (and the console pins no session), so they are no-ops here.
fn plan_failed_statement_metadata_invalidation(sql: &str) -> WriteInvalidation {
    if !my_dbms_connectors::query_may_write(sql) || !my_dbms_connectors::query_is_ddl(sql) {
        return WriteInvalidation::NotAWrite;
    }
    match my_dbms_connectors::ddl_touched_tables(sql) {
        Some(tables) => WriteInvalidation::Tables(tables),
        None => WriteInvalidation::WholeDatabase,
    }
}

impl ExplorerEngine {
    fn profile_access_mode(&self, profile_id: &str) -> Result<AccessMode, ExplorerError> {
        validate_profile_id(profile_id)?;
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .connection_profiles()
            .read(&ConnectionProfileId::new(profile_id))
            .map_err(|_| ExplorerError::Persistence)?
            .ok_or(ExplorerError::ProfileNotFound)
            .map(|profile| profile.access_mode())
    }

    fn fetch_browse_page(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
    ) -> Result<TablePageRecord, ExplorerError> {
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns = self.columns_for_table(profile_id, database, table, &explorer)?;
        let request = browse_request(input.clone());
        let first = self.runtime.block_on(async {
            explorer
                .fetch_page_with_columns(database, table, columns.as_slice(), &request)
                .await
        });
        match first {
            Ok(page) => Ok(table_page_record(page, pool_reused, connection_ms)),
            Err(error) if is_retryable_browse_error(&error) => {
                self.fetch_browse_page_with_fresh_state(profile_id, database, table, input)
            }
            Err(error) => Err(map_connector_error(&error)),
        }
    }

    /// Retries one browse that failed against cached schema or a pooled
    /// connection that died while the machine slept or the network dropped.
    /// The stale pool is evicted so the retry dials fresh, columns are
    /// described live, and the durable schema cache is rewritten only when
    /// that live describe succeeds — a network that is still down therefore
    /// keeps the last good cached schema instead of deleting it. A retry
    /// failure maps through the normal connector mapping, so a connection
    /// that is still down surfaces as a connection error (which a later
    /// Retry or Cmd-R can clear) instead of a sticky schema banner.
    fn fetch_browse_page_with_fresh_state(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
    ) -> Result<TablePageRecord, ExplorerError> {
        if let Ok(mut explorers) = self.explorers.lock() {
            explorers.remove(profile_id);
        }
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns: Vec<ColumnDescription> = self
            .runtime
            .block_on(async { explorer.describe_table(database, table).await })
            .map_err(|error| map_connector_error(&error))?;
        self.write_cached_schema(profile_id, database, table, &columns, None, &[])?;
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        let columns = Arc::new(columns);
        self.remember_columns(&key, Arc::clone(&columns))?;
        let request = browse_request(input);
        self.runtime.block_on(async {
            explorer
                .fetch_page_with_columns(database, table, columns.as_slice(), &request)
                .await
                .map(|page| table_page_record(page, pool_reused, connection_ms))
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Rust-only multi-sort fetch. Mirrors [`Self::fetch_browse_page`] and
    /// threads the ordered secondary keys through to the connector's multi-key
    /// query, including the same stale-schema / dead-pool retry.
    fn fetch_browse_page_with_sorts(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
        extra_sorts: &[TableSortInput],
    ) -> Result<TablePageRecord, ExplorerError> {
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns = self.columns_for_table(profile_id, database, table, &explorer)?;
        let request = browse_request(input.clone());
        let domain_sorts = extra_sorts
            .iter()
            .cloned()
            .map(table_sort_from_input)
            .collect::<Vec<_>>();
        let first = self.runtime.block_on(async {
            explorer
                .fetch_page_with_columns_and_sorts(
                    database,
                    table,
                    columns.as_slice(),
                    &request,
                    &domain_sorts,
                )
                .await
        });
        match first {
            Ok(page) => Ok(table_page_record(page, pool_reused, connection_ms)),
            Err(error) if is_retryable_browse_error(&error) => self
                .fetch_browse_page_with_sorts_and_fresh_state(
                    profile_id,
                    database,
                    table,
                    input,
                    extra_sorts,
                ),
            Err(error) => Err(map_connector_error(&error)),
        }
    }

    /// Retry counterpart of [`Self::fetch_browse_page_with_sorts`].
    fn fetch_browse_page_with_sorts_and_fresh_state(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
        extra_sorts: &[TableSortInput],
    ) -> Result<TablePageRecord, ExplorerError> {
        if let Ok(mut explorers) = self.explorers.lock() {
            explorers.remove(profile_id);
        }
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns: Vec<ColumnDescription> = self
            .runtime
            .block_on(async { explorer.describe_table(database, table).await })
            .map_err(|error| map_connector_error(&error))?;
        self.write_cached_schema(profile_id, database, table, &columns, None, &[])?;
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        let columns = Arc::new(columns);
        self.remember_columns(&key, Arc::clone(&columns))?;
        let request = browse_request(input);
        let domain_sorts = extra_sorts
            .iter()
            .cloned()
            .map(table_sort_from_input)
            .collect::<Vec<_>>();
        self.runtime.block_on(async {
            explorer
                .fetch_page_with_columns_and_sorts(
                    database,
                    table,
                    columns.as_slice(),
                    &request,
                    &domain_sorts,
                )
                .await
                .map(|page| table_page_record(page, pool_reused, connection_ms))
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Rust-only keyset fetch. Mirrors [`Self::fetch_browse_page`] — including
    /// the stale-schema / dead-pool retry — with the continuation cursor passed
    /// through to the connector.
    fn fetch_keyset_browse_page(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
    ) -> Result<KeysetBrowsePageRecord, ExplorerError> {
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns = self.columns_for_table(profile_id, database, table, &explorer)?;
        let request = browse_request(input.clone());
        let domain_cursor = keyset_domain_cursor(cursor);
        let first = self.runtime.block_on(async {
            explorer
                .fetch_keyset_page_with_columns(
                    database,
                    table,
                    columns.as_slice(),
                    &request,
                    domain_cursor.as_deref(),
                )
                .await
        });
        match first {
            Ok(page) => Ok(keyset_browse_page_record(page, pool_reused, connection_ms)),
            Err(error) if is_retryable_browse_error(&error) => self
                .fetch_keyset_browse_page_with_fresh_state(
                    profile_id, database, table, input, cursor,
                ),
            Err(error) => Err(map_connector_error(&error)),
        }
    }

    /// Retry counterpart of [`Self::fetch_keyset_browse_page`].
    #[allow(clippy::too_many_arguments)]
    fn fetch_keyset_browse_page_with_fresh_state(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: TableBrowseInput,
        cursor: Option<&[PrimaryKeyValueInput]>,
    ) -> Result<KeysetBrowsePageRecord, ExplorerError> {
        if let Ok(mut explorers) = self.explorers.lock() {
            explorers.remove(profile_id);
        }
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(profile_id)?;
        let columns: Vec<ColumnDescription> = self
            .runtime
            .block_on(async { explorer.describe_table(database, table).await })
            .map_err(|error| map_connector_error(&error))?;
        self.write_cached_schema(profile_id, database, table, &columns, None, &[])?;
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        let columns = Arc::new(columns);
        self.remember_columns(&key, Arc::clone(&columns))?;
        let request = browse_request(input);
        let domain_cursor = keyset_domain_cursor(cursor);
        self.runtime.block_on(async {
            explorer
                .fetch_keyset_page_with_columns(
                    database,
                    table,
                    columns.as_slice(),
                    &request,
                    domain_cursor.as_deref(),
                )
                .await
                .map(|page| keyset_browse_page_record(page, pool_reused, connection_ms))
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Rust-only keyset browse inside the same tab-scoped process cache as
    /// [`Self::browse_page_in_session`]. The continuation cursor is part of the
    /// cache identity and the 128 MiB byte accounting; schema generation
    /// fencing and refresh bypass behave identically to the exported path.
    ///
    /// # Errors
    ///
    /// Returns an engine error for an invalid session id, a poisoned cache
    /// lock, a missing profile, or a connector fetch/timeout failure.
    // Owned inputs are part of the Rust-only ABI consumed by the Rune app.
    #[allow(
        clippy::needless_pass_by_value,
        clippy::too_many_arguments,
        clippy::too_many_lines
    )]
    pub fn browse_keyset_page_in_session(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
        cursor: Option<Vec<PrimaryKeyValueInput>>,
        refresh: bool,
        known_schema_generation: Option<u64>,
    ) -> Result<KeysetBrowsePageRecord, ExplorerError> {
        validate_session_id(&session_id)?;
        let key = TableSessionKey {
            session_id,
            profile_id: profile_id.clone(),
            database: database.clone(),
            table: table.clone(),
        };
        if !refresh {
            let cache_started = Instant::now();
            let hit = self
                .table_sessions
                .lock()
                .map_err(|_| ExplorerError::Initialization)?
                .matching_page_with_cursor(&key, &input, cursor.as_deref());
            if let Some((page, next_primary_key)) = hit {
                tracing::debug!(
                    event = "table_page_cache",
                    phase = "end",
                    outcome = "hit",
                    keyset = true,
                    elapsed_us = elapsed_us(cache_started)
                );
                self.diagnostics.record_signal(
                    "table_page_cache",
                    Some(&database),
                    Some(&table),
                    ConnectorDiagnosticOutcome::Success,
                    ConnectorDiagnosticDetails {
                        cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                        rows: Some(u64::from(page.row_count)),
                        columns: Some(u64::from(page.column_count)),
                        ..ConnectorDiagnosticDetails::default()
                    },
                );
                self.buffer_usage(Self::browse_usage_event(
                    &profile_id,
                    &database,
                    &table,
                    &input,
                    false,
                    true,
                    page.effective_sort.as_ref(),
                    None,
                    Some(elapsed_ms_u64(cache_started)),
                ));
                return Ok(KeysetBrowsePageRecord {
                    page: shared_page_for_known_schema(page, known_schema_generation),
                    next_primary_key,
                });
            }
            self.diagnostics.record_signal(
                "table_page_cache",
                Some(&database),
                Some(&table),
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
        }

        let started = Instant::now();
        tracing::info!(event = "table_page_keyset", phase = "start");
        let prior = self
            .table_sessions
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .prior_input(&key);
        let fetched = self.fetch_keyset_browse_page(
            &profile_id,
            &database,
            &table,
            input.clone(),
            cursor.as_deref(),
        );
        let result = fetched.and_then(|record| {
            let next_primary_key = record.next_primary_key.clone();
            let shared = Arc::new(record.page);
            let evictions = self
                .table_sessions
                .lock()
                .map_err(|_| ExplorerError::Initialization)?
                .insert_with_cursor(
                    key.clone(),
                    input.clone(),
                    cursor.clone(),
                    next_primary_key.clone(),
                    Arc::clone(&shared),
                );
            self.record_browse_miss(
                &profile_id,
                &database,
                &table,
                &input,
                refresh,
                prior.as_ref(),
                &shared,
                elapsed_ms_u64(started),
            );
            if evictions > 0 {
                self.diagnostics.record_signal(
                    "table_page_cache",
                    Some(&database),
                    Some(&table),
                    ConnectorDiagnosticOutcome::Success,
                    ConnectorDiagnosticDetails {
                        cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                        ..ConnectorDiagnosticDetails::default()
                    },
                );
            }
            Ok(KeysetBrowsePageRecord {
                page: shared_page_for_known_schema(shared, known_schema_generation),
                next_primary_key,
            })
        });
        tracing::debug!(
            event = "table_page_keyset",
            phase = "end",
            outcome = if result.is_ok() { "success" } else { "error" },
            elapsed_us = elapsed_us(started)
        );
        result
    }

    fn explorer_for_profile(
        &self,
        profile_id: &str,
    ) -> Result<(ProfileExplorer, bool, u64), ExplorerError> {
        validate_profile_id(profile_id)?;
        let started = Instant::now();
        let epoch = self.pool_epoch.load(Ordering::Acquire);
        if let Some(explorer) = self
            .explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(profile_id, epoch)
        {
            tracing::debug!(
                event = "explorer_pool_acquire",
                phase = "end",
                outcome = "success",
                explorer_reused = true,
                elapsed_ms = elapsed_ms(started)
            );
            self.diagnostics.record_signal(
                "explorer_pool_acquire",
                None,
                None,
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    explorer_reused: Some(true),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
            return Ok((explorer, true, elapsed_ms(started)));
        }

        tracing::info!(
            event = "explorer_pool_acquire",
            phase = "start",
            explorer_reused = false
        );
        let target = match self.profile_target(profile_id) {
            Ok(target) => target,
            Err(error) => {
                tracing::error!(
                    event = "explorer_pool_acquire",
                    phase = "end",
                    outcome = "failure",
                    explorer_reused = false,
                    elapsed_ms = elapsed_ms(started),
                    error_kind = explorer_error_kind(&error)
                );
                return Err(error);
            }
        };
        let Ok(explorer) = self
            .runtime
            .block_on(open_pool_explorer(target, Arc::clone(&self.diagnostics)))
        else {
            tracing::error!(
                event = "explorer_pool_acquire",
                phase = "end",
                outcome = "failure",
                explorer_reused = false,
                elapsed_ms = elapsed_ms(started),
                error_kind = "connection"
            );
            return Err(ExplorerError::Connection);
        };
        self.explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .publish(
                profile_id.to_owned(),
                explorer.clone(),
                epoch,
                self.pool_epoch.load(Ordering::Acquire),
            );
        tracing::info!(
            event = "explorer_pool_acquire",
            phase = "end",
            outcome = "success",
            explorer_reused = false,
            elapsed_ms = elapsed_ms(started)
        );
        self.diagnostics.record_signal(
            "explorer_pool_acquire",
            None,
            None,
            ConnectorDiagnosticOutcome::Success,
            ConnectorDiagnosticDetails {
                explorer_reused: Some(false),
                ..ConnectorDiagnosticDetails::default()
            },
        );
        Ok((explorer, false, elapsed_ms(started)))
    }

    fn invalidate_explorer(&self, profile_id: &str) -> Result<(), ExplorerError> {
        self.explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove(profile_id);
        self.profile_name_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove(profile_id);
        self.table_sessions
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove_profile(profile_id);
        {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            memo.retain_profile(profile_id);
        }
        self.table_catalog_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .retain_profile(profile_id);
        self.bump_schema_generation();
        Ok(())
    }

    /// Reads this engine connection's current `PRAGMA data_version`.
    fn current_data_version(&self) -> Result<i64, ExplorerError> {
        let store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store.data_version().map_err(|_| ExplorerError::Persistence)
    }

    /// Bumps the completion generation and drops every cached result built
    /// against an older one. Called from every path that can stale-date schema
    /// or catalog data visible to completion.
    fn bump_schema_generation(&self) {
        let generation = self.schema_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut memo) = self.completion_memo.lock() {
            memo.entries
                .retain(|(_, _, entry_generation), _| *entry_generation == generation);
        }
    }

    fn profile_target(&self, profile_id: &str) -> Result<ProfileTarget, ExplorerError> {
        validate_profile_id(profile_id)?;
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let profile = store
            .connection_profiles()
            .read(&ConnectionProfileId::new(profile_id))
            .map_err(|_| ExplorerError::Persistence)?
            .ok_or(ExplorerError::ProfileNotFound)?;
        let credential = store
            .credentials()
            .read(&CredentialProfileId::new(profile_id))
            .map_err(|_| ExplorerError::Persistence)?
            .ok_or(ExplorerError::ProfileNotFound)?;
        let connect_timeout_secs = store.settings().read_connect_timeout_secs().unwrap_or(None);
        let query_timeout_secs = store.settings().read_query_timeout_secs().unwrap_or(None);
        ProfileTarget::resolve(
            &profile,
            credential.credential().expose().to_owned(),
            connect_timeout_secs,
            query_timeout_secs,
        )
    }

    fn default_database_for_profile(
        &self,
        profile_id: &str,
    ) -> Result<Option<String>, ExplorerError> {
        validate_profile_id(profile_id)?;
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .connection_profiles()
            .read(&ConnectionProfileId::new(profile_id))
            .map_err(|_| ExplorerError::Persistence)?
            .ok_or(ExplorerError::ProfileNotFound)
            .map(|profile| profile.default_database().map(ToOwned::to_owned))
    }

    /// Builds one completion result from the current table-name and column
    /// memos. Kept separate from the exported `complete_sql` so the generation
    /// fence can wrap the whole read sequence.
    fn build_completion_candidates(
        &self,
        profile_id: &str,
        database: &str,
        sql_text: &str,
        caret: u64,
        active_table: Option<&str>,
        data_version: i64,
    ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
        let references = completion::referenced_tables(sql_text, MAX_COMPLETION_REFERENCED_TABLES);
        let table_names: Vec<String> = self
            .table_catalog_impl(
                profile_id.to_owned(),
                database.to_owned(),
                false,
                Some(data_version),
            )?
            .tables;
        let active_table = active_table.filter(|name| !name.is_empty());
        let mut resolved: Vec<ReferencedTableColumns> = Vec::with_capacity(references.len());
        let mut active: Option<ReferencedTableColumns> = None;
        if !references.is_empty() || active_table.is_some() {
            let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
            for reference in references {
                resolved.extend(self.completion_table_columns(
                    profile_id,
                    database,
                    reference.table,
                    reference.alias,
                    &explorer,
                    data_version,
                ));
            }
            if let Some(table) = active_table {
                active = self.completion_table_columns(
                    profile_id,
                    database,
                    table.to_owned(),
                    None,
                    &explorer,
                    data_version,
                );
            }
        }
        let caret = usize::try_from(caret).unwrap_or(0);
        Ok(completion::complete_with_active_table(
            sql_text,
            caret,
            &table_names,
            &resolved,
            active.as_ref(),
        )
        .into_iter()
        .map(|item| SqlCompletionRecord {
            kind: match item.kind {
                CompletionKind::Keyword => SqlCompletionKind::Keyword,
                CompletionKind::Table => SqlCompletionKind::Table,
                CompletionKind::Column => SqlCompletionKind::Column,
            },
            label: item.label,
            detail: item.detail,
        })
        .collect())
    }

    /// Resolves one table's columns for completion. A table that cannot be
    /// resolved (renamed, dropped, or inaccessible) yields `None`, so it
    /// contributes no column suggestions instead of failing the request.
    fn completion_table_columns(
        &self,
        profile_id: &str,
        database: &str,
        table: String,
        alias: Option<String>,
        explorer: &ProfileExplorer,
        data_version: i64,
    ) -> Option<ReferencedTableColumns> {
        let columns = self
            .columns_for_table_with_version(profile_id, database, &table, explorer, data_version)
            .ok()?;
        Some(ReferencedTableColumns {
            table,
            alias,
            columns: columns
                .iter()
                .map(|column| (column.name.clone(), column.data_type.clone()))
                .collect(),
        })
    }

    /// Returns the columns for one table, preferring the in-process memo and
    /// then the durable schema cache. On a cache miss, fetches fresh columns
    /// from `explorer` and writes them through to the cache before returning.
    fn columns_for_table(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        explorer: &ProfileExplorer,
    ) -> Result<Arc<Vec<ColumnDescription>>, ExplorerError> {
        let data_version = self.current_data_version()?;
        self.columns_for_table_with_version(profile_id, database, table, explorer, data_version)
    }

    /// Same as [`Self::columns_for_table`] but reuses the caller's store version
    /// for every memo check on this request instead of re-reading `PRAGMA
    /// data_version` once per referenced table.
    fn columns_for_table_with_version(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        explorer: &ProfileExplorer,
        data_version: i64,
    ) -> Result<Arc<Vec<ColumnDescription>>, ExplorerError> {
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        if let Some(columns) =
            self.cached_columns_with_version(&key, profile_id, database, table, data_version)?
        {
            self.diagnostics.record_signal(
                "schema_cache",
                Some(database),
                Some(table),
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                    columns: Some(columns.len() as u64),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
            return Ok(columns);
        }
        self.diagnostics.record_signal(
            "schema_cache",
            Some(database),
            Some(table),
            ConnectorDiagnosticOutcome::Success,
            ConnectorDiagnosticDetails {
                cache_state: Some(ConnectorDiagnosticCacheState::Miss),
                ..ConnectorDiagnosticDetails::default()
            },
        );
        let fetched = self.runtime.block_on(async {
            explorer
                .describe_table(database, table)
                .await
                .map_err(|error| map_connector_error(&error))
        })?;
        self.write_cached_schema(profile_id, database, table, &fetched, None, &[])?;
        let columns = Arc::new(fetched);
        self.remember_columns_stamped(&key, Arc::clone(&columns), data_version)?;
        Ok(columns)
    }

    /// Resolves columns without touching the network: memo first (validated
    /// against the current store epoch), then the durable schema cache with
    /// memoization of whatever it returns.
    #[cfg(test)]
    fn cached_columns(
        &self,
        key: &(String, String, String),
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> Result<Option<Arc<Vec<ColumnDescription>>>, ExplorerError> {
        // Capture the store version before reading the durable row. Another
        // engine may commit a newer row between the read and the memo insert;
        // stamping with that older version makes the next epoch check drop the
        // stale entry instead of serving it indefinitely.
        let data_version = self.current_data_version()?;
        self.cached_columns_with_version(key, profile_id, database, table, data_version)
    }

    fn cached_columns_with_version(
        &self,
        key: &(String, String, String),
        profile_id: &str,
        database: &str,
        table: &str,
        data_version: i64,
    ) -> Result<Option<Arc<Vec<ColumnDescription>>>, ExplorerError> {
        if let Some(columns) = {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            self.refresh_schema_memo_epoch_with_version(&mut memo, data_version);
            let found = memo.entries.get(key).cloned();
            if found.is_some() {
                memo.touch(key);
            }
            found
        } {
            return Ok(Some(columns));
        }
        if let Some(columns) = self.read_cached_columns(profile_id, database, table)? {
            let columns = Arc::new(columns);
            self.remember_columns_stamped(key, Arc::clone(&columns), data_version)?;
            return Ok(Some(columns));
        }
        Ok(None)
    }

    fn remember_columns(
        &self,
        key: &SchemaMemoKey,
        columns: Arc<Vec<ColumnDescription>>,
    ) -> Result<(), ExplorerError> {
        let data_version = self.current_data_version()?;
        self.remember_columns_stamped(key, columns, data_version)
    }

    /// Same as [`Self::remember_columns`] but stamps the entry with the version
    /// the caller captured *before* it read the payload. Stamping with a later
    /// version would let a payload read before another engine's commit
    /// masquerade as current and never be revalidated.
    fn remember_columns_stamped(
        &self,
        key: &SchemaMemoKey,
        columns: Arc<Vec<ColumnDescription>>,
        data_version: i64,
    ) -> Result<(), ExplorerError> {
        let mut memo = self
            .schema_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?;
        let evicted = memo.insert_columns(key, columns, data_version);
        drop(memo);
        if evicted {
            self.diagnostics.record_signal(
                "schema_cache",
                None,
                None,
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
        }
        Ok(())
    }

    /// Rust-only read of one table's foreign-key metadata from the in-memory
    /// schema tier. Never exported to `UniFFI` so existing Swift signatures stay
    /// untouched. Returns `None` when the column has no unambiguous FK or the
    /// metadata has not been fetched for this table yet.
    pub fn cached_foreign_key(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        column: &str,
    ) -> Option<ForeignKeyDescription> {
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        let keys = {
            let mut memo = self.schema_memo.lock().ok()?;
            self.refresh_schema_memo_epoch(&mut memo).ok()?;
            memo.foreign_keys.get(&key).cloned()
        }?;
        connector_foreign_key_target(&keys, column).cloned()
    }

    /// Rust-only population of the in-memory foreign-key tier. A table is
    /// fetched at most once per store epoch; nothing is written to durable
    /// state. Callers must invoke this on the worker thread before a synchronous
    /// UI menu build needs [`Self::cached_foreign_key`].
    ///
    /// # Errors
    ///
    /// Returns an explorer error when the profile is invalid, no pool can be
    /// opened, or the metadata query fails. Browse callers treat this as
    /// best-effort and leave the menu action unavailable on failure.
    pub fn ensure_foreign_keys(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> Result<Vec<ForeignKeyDescription>, ExplorerError> {
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        if let Some(cached) = {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            self.refresh_schema_memo_epoch(&mut memo)?;
            memo.foreign_keys.get(&key).cloned()
        } {
            return Ok((*cached).clone());
        }
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let fetched = self
            .runtime
            .block_on(foreign_key_queries::fetch_foreign_keys(
                &explorer, database, table,
            ))
            .map_err(|error| map_connector_error(&error))?;
        let data_version = self.current_data_version()?;
        let mut memo = self
            .schema_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?;
        memo.insert_foreign_keys(&key, Arc::new(fetched.clone()), data_version);
        Ok(fetched)
    }

    /// Drops only memo entries stamped against a store version other than the
    /// current one. Entries already rebuilt against the current version survive
    /// instead of being cleared with the rest. Own writes never bump this
    /// connection's `PRAGMA data_version`, so the check is free of churn for
    /// this engine's own write-throughs; those use explicit invalidation.
    fn refresh_schema_memo_epoch(&self, memo: &mut SchemaMemo) -> Result<(), ExplorerError> {
        let data_version = self.current_data_version()?;
        self.refresh_schema_memo_epoch_with_version(memo, data_version);
        Ok(())
    }

    fn refresh_schema_memo_epoch_with_version(&self, memo: &mut SchemaMemo, data_version: i64) {
        if memo.sync_version(data_version) {
            self.bump_schema_generation();
        }
    }

    /// Returns the ordered primary-key column names for one table, preferring
    /// the in-process memo and fetching live only on a miss.
    ///
    /// The memo entry is invalidated exactly where column metadata is:
    /// explicit schema refresh, table-overview refresh, and profile
    /// save/delete. An external store write discards it through the shared
    /// memo epoch. No diagnostics signal is recorded so existing cache-hit
    /// accounting is unchanged. Connector errors cross through `map_error`
    /// so each caller preserves its existing error contract.
    fn primary_keys_for_table(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        explorer: &ProfileExplorer,
        map_error: impl FnOnce(&ConnectorError) -> ExplorerError,
    ) -> Result<Arc<Vec<String>>, ExplorerError> {
        let key = (profile_id.to_owned(), database.to_owned(), table.to_owned());
        if let Some(cached) = {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            self.refresh_schema_memo_epoch(&mut memo)?;
            let found = memo.primary_keys.get(&key).cloned();
            if found.is_some() {
                memo.touch(&key);
            }
            found
        } {
            return Ok(cached);
        }
        // Capture before the fetch so a concurrent commit is not mistaken for
        // the version the fetched metadata belongs to.
        let data_version = self.current_data_version()?;
        let fetched = self
            .runtime
            .block_on(async { explorer.describe_primary_key(database, table).await })
            .map_err(|error| map_error(&error))?;
        let cached = Arc::new(fetched);
        self.remember_primary_keys_stamped(&key, Arc::clone(&cached), data_version)?;
        Ok(cached)
    }

    #[cfg(test)]
    fn remember_primary_keys(
        &self,
        key: &SchemaMemoKey,
        primary_keys: Arc<Vec<String>>,
    ) -> Result<(), ExplorerError> {
        let data_version = self.current_data_version()?;
        self.remember_primary_keys_stamped(key, primary_keys, data_version)
    }

    fn remember_primary_keys_stamped(
        &self,
        key: &SchemaMemoKey,
        primary_keys: Arc<Vec<String>>,
        data_version: i64,
    ) -> Result<(), ExplorerError> {
        let mut memo = self
            .schema_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?;
        let evicted = memo.insert_primary_keys(key, primary_keys, data_version);
        drop(memo);
        if evicted {
            self.diagnostics.record_signal(
                "schema_cache",
                None,
                None,
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
        }
        Ok(())
    }

    /// Resolves the decoded table catalog without touching the network: memo
    /// first (validated against the current store epoch), then the durable
    /// catalog cache with memoization of whatever it returns.
    #[cfg(test)]
    fn cached_table_catalog(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<Option<TableCatalogMemoValue>, ExplorerError> {
        let data_version = self.current_data_version()?;
        self.cached_table_catalog_with_version(profile_id, database, data_version)
    }

    fn cached_table_catalog_with_version(
        &self,
        profile_id: &str,
        database: &str,
        data_version: i64,
    ) -> Result<Option<TableCatalogMemoValue>, ExplorerError> {
        let key = (profile_id.to_owned(), database.to_owned());
        let (found, version_changed) = {
            let mut memo = self
                .table_catalog_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            let changed = memo.sync_version(data_version);
            let found = memo.entries.get(&key).cloned();
            if found.is_some() {
                memo.touch(&key);
            }
            (found, changed)
        };
        if version_changed {
            self.bump_schema_generation();
        }
        if let Some(cached) = found {
            return Ok(Some(cached));
        }
        if let Some(cached) = self.read_cached_table_catalog(profile_id, database)? {
            let cached = Arc::new(cached);
            // Reuse the version captured before the durable read: a commit
            // between the read and this insert must leave the entry stale so
            // the next epoch check refreshes it.
            self.remember_table_catalog_stamped(
                profile_id.to_owned(),
                database.to_owned(),
                Arc::clone(&cached),
                data_version,
            )?;
            return Ok(Some(cached));
        }
        Ok(None)
    }

    fn remember_table_catalog(
        &self,
        profile_id: String,
        database: String,
        catalog: TableCatalogMemoValue,
    ) -> Result<(), ExplorerError> {
        let data_version = self.current_data_version()?;
        self.remember_table_catalog_stamped(profile_id, database, catalog, data_version)
    }

    fn remember_table_catalog_stamped(
        &self,
        profile_id: String,
        database: String,
        catalog: TableCatalogMemoValue,
        data_version: i64,
    ) -> Result<(), ExplorerError> {
        let mut memo = self
            .table_catalog_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?;
        let evicted = memo.insert(&(profile_id, database), catalog, data_version);
        drop(memo);
        if evicted {
            self.diagnostics.record_signal(
                "table_catalog_cache",
                None,
                None,
                ConnectorDiagnosticOutcome::Success,
                ConnectorDiagnosticDetails {
                    cache_state: Some(ConnectorDiagnosticCacheState::Eviction),
                    ..ConnectorDiagnosticDetails::default()
                },
            );
        }
        Ok(())
    }

    /// Drops both the memo entry and the durable row for one database's table
    /// catalog, mirroring [`Self::invalidate_cached_columns`].
    fn invalidate_cached_table_catalog(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<(), ExplorerError> {
        self.table_catalog_memo
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove(&(profile_id.to_owned(), database.to_owned()));
        self.bump_schema_generation();
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_catalog_cache()
            .invalidate(&ConnectionProfileId::new(profile_id), database)
            .map_err(|_| ExplorerError::Persistence)?;
        Ok(())
    }

    fn read_cached_columns(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> Result<Option<Vec<ColumnDescription>>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_schema_cache()
            .read(&ConnectionProfileId::new(profile_id), database, table)
            .map_err(|_| ExplorerError::Persistence)
            .map(|cached| {
                cached
                    .map(|schema| {
                        schema
                            .columns
                            .into_iter()
                            .map(column_description_from_cached)
                            .collect::<Vec<_>>()
                    })
                    // Empty rows predate the rule that missing tables are never
                    // persisted; reading them as misses lets the table be described.
                    .filter(|columns| !columns.is_empty())
            })
    }

    fn write_cached_schema(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        stats: Option<&TableStats>,
        indexes: &[TableIndexDescription],
    ) -> Result<(), ExplorerError> {
        // A table always has at least one column, so an empty description means
        // the table is missing. Persisting that would mask the table once it is
        // created, until the next database-scope invalidation.
        if columns.is_empty() {
            return Ok(());
        }
        let schema = CachedTableSchema {
            columns: columns.iter().map(cached_column_from_description).collect(),
            stats: stats.map(cached_table_stats),
            indexes: indexes.iter().map(cached_table_index).collect(),
        };
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_schema_cache()
            .write(
                &ConnectionProfileId::new(profile_id),
                database,
                table,
                &schema,
            )
            .map_err(|_| ExplorerError::Persistence)
    }

    fn invalidate_cached_columns(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> Result<(), ExplorerError> {
        {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            memo.remove(&(profile_id.to_owned(), database.to_owned(), table.to_owned()));
        }
        self.bump_schema_generation();
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_schema_cache()
            .invalidate(&ConnectionProfileId::new(profile_id), database, table)
            .map_err(|_| ExplorerError::Persistence)?;
        Ok(())
    }

    /// Drops the in-process column and primary-key memos and the durable schema
    /// rows for one database, leaving retained browse sessions untouched. Runs
    /// on explicit catalog refresh and after writes so tables created or
    /// altered outside the memo's view are described again.
    fn invalidate_database_schema(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<(), ExplorerError> {
        {
            let mut memo = self
                .schema_memo
                .lock()
                .map_err(|_| ExplorerError::Initialization)?;
            memo.retain_database(profile_id, database);
        }
        self.bump_schema_generation();
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_schema_cache()
            .invalidate_database(&ConnectionProfileId::new(profile_id), database)
            .map_err(|_| ExplorerError::Persistence)
    }

    /// Drops only the retained table sessions for a certainly named single
    /// table after a successful DML write. Column metadata and the table
    /// catalog are untouched because single-table DML cannot change them, so
    /// unrelated grids and their filters survive unchanged. Called only when
    /// [`write_touched_tables`] proved the statement's single target.
    fn invalidate_write_tables(
        &self,
        profile_id: &str,
        database: &str,
        tables: &[String],
    ) -> Result<(), ExplorerError> {
        self.table_sessions
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove_tables(profile_id, database, tables);
        Ok(())
    }

    /// Drops every cached artifact a write statement may have stale-dated for
    /// one database: the in-process column and primary-key memos, the durable
    /// schema rows, the retained browse sessions, and the table-name catalog
    /// (DDL may add or drop tables). Runs after a successful ad-hoc write so
    /// the next browse re-describes live instead of serving pre-write
    /// metadata. Reads never call this.
    fn invalidate_database_scope(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<(), ExplorerError> {
        self.invalidate_database_schema(profile_id, database)?;
        self.table_sessions
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove_database(profile_id, database);
        self.invalidate_cached_table_catalog(profile_id, database)?;
        Ok(())
    }

    /// Metadata-only counterpart of [`Self::invalidate_database_scope`] for a
    /// statement that failed. Drops the in-process column/PK memos for the
    /// touched tables (or the whole database when they are unknown) and the
    /// table-name catalog, but never touches retained browse sessions, so a
    /// return to a visited table still uses its page snapshot. Completes
    /// synchronously before the failed statement's error is returned.
    fn invalidate_failed_ddl_metadata(
        &self,
        profile_id: &str,
        database: &str,
        plan: &WriteInvalidation,
    ) -> Result<(), ExplorerError> {
        match plan {
            WriteInvalidation::NotAWrite => {}
            WriteInvalidation::Tables(tables) => {
                for table in tables {
                    self.invalidate_cached_columns(profile_id, database, table)?;
                }
            }
            WriteInvalidation::WholeDatabase => {
                self.invalidate_database_schema(profile_id, database)?;
            }
        }
        self.invalidate_cached_table_catalog(profile_id, database)
    }

    fn read_cached_database_catalog(
        &self,
        profile_id: &str,
    ) -> Result<Option<CachedDatabaseCatalog>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .database_catalog_cache()
            .read(&ConnectionProfileId::new(profile_id))
            .map_err(|_| ExplorerError::Persistence)
    }

    fn write_cached_database_catalog(
        &self,
        profile_id: &str,
        databases: &[String],
        has_more: bool,
    ) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .database_catalog_cache()
            .write(&ConnectionProfileId::new(profile_id), databases, has_more)
            .map_err(|_| ExplorerError::Persistence)
    }

    /// Fetches the full, unfiltered, `MAX_LIST_RESULTS`-bounded database
    /// catalog live and writes it through to the durable cache.
    fn fetch_and_cache_database_catalog(
        &self,
        profile_id: &str,
    ) -> Result<CachedDatabaseCatalog, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let page = self.runtime.block_on(async {
            explorer
                .list_databases(None, MAX_LIST_RESULTS)
                .await
                .map_err(|error| map_connector_error(&error))
        })?;
        let databases: Vec<String> = page.items.into_iter().map(|name| name.0).collect();
        self.write_cached_database_catalog(profile_id, &databases, page.has_more)?;
        Ok(CachedDatabaseCatalog {
            databases,
            has_more: page.has_more,
        })
    }

    fn read_cached_table_catalog(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<Option<CachedTableCatalog>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_catalog_cache()
            .read(&ConnectionProfileId::new(profile_id), database)
            .map_err(|_| ExplorerError::Persistence)
    }

    fn write_cached_table_catalog(
        &self,
        profile_id: &str,
        database: &str,
        tables: &[String],
        has_more: bool,
    ) -> Result<(), ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .table_catalog_cache()
            .write(
                &ConnectionProfileId::new(profile_id),
                database,
                tables,
                has_more,
            )
            .map_err(|_| ExplorerError::Persistence)
    }

    /// Fetches the full, `MAX_LIST_RESULTS`-bounded table catalog live and
    /// writes it through to the durable cache.
    fn fetch_and_cache_table_catalog(
        &self,
        profile_id: &str,
        database: &str,
    ) -> Result<CachedTableCatalog, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(profile_id)?;
        let page = self.runtime.block_on(async {
            explorer
                .list_tables(database)
                .await
                .map_err(|error| map_connector_error(&error))
        })?;
        let tables: Vec<String> = page.items.into_iter().map(|name| name.0).collect();
        self.write_cached_table_catalog(profile_id, database, &tables, page.has_more)?;
        Ok(CachedTableCatalog {
            tables,
            has_more: page.has_more,
        })
    }
}

impl ExplorerEngine {
    /// Pushes one usage event to the bounded in-memory buffer. String fields
    /// are truncated to their durable caps so a later batch insert cannot
    /// fail validation; values, credentials, hosts, and ports are never
    /// accepted by the event type at all.
    fn buffer_usage(&self, mut item: BufferedUsageEvent) {
        sanitize_usage_event(&mut item.event);
        let Ok(mut buffer) = self.usage_buffer.lock() else {
            return;
        };
        if buffer.len() >= MAX_USAGE_BUFFER_EVENTS {
            buffer.pop_front();
            self.usage_dropped.fetch_add(1, Ordering::Relaxed);
        }
        buffer.push_back(item);
    }

    /// Flushes buffered usage events to `SQLite` with flush-time enrichment:
    /// profile display names resolve from the memo/store, and sort-indexed
    /// flags resolve from the durable schema cache. Runs only on the
    /// debounced saver path, the session-summary path, and the idle cleanup
    /// task — never on the decode or query path. Failures are traced with
    /// fixed fields and never fail the caller.
    fn flush_usage_buffer(&self) {
        let pending: Vec<BufferedUsageEvent> = if let Ok(mut buffer) = self.usage_buffer.lock() {
            buffer.drain(..).collect()
        } else {
            tracing::error!(
                event = "usage_flush",
                phase = "end",
                outcome = "failure",
                error_kind = "initialization"
            );
            return;
        };
        if pending.is_empty() {
            return;
        }
        let reported = u64::try_from(pending.len()).unwrap_or(u64::MAX);
        let mut names: HashMap<String, Option<String>> = HashMap::new();
        for item in &pending {
            if let Some(profile_id) = &item.profile_id {
                if !names.contains_key(profile_id) {
                    names.insert(profile_id.clone(), self.resolve_profile_name(profile_id));
                }
            }
        }
        let mut events: Vec<UsageEvent> = Vec::with_capacity(pending.len());
        for item in &pending {
            let mut event = item.event.clone();
            if let Some(profile_id) = &item.profile_id {
                if event.profile_name.is_none() {
                    event.profile_name = names.get(profile_id).cloned().flatten();
                }
                if event.sort_column.is_some() && event.sort_indexed.is_none() {
                    event.sort_indexed = self.cached_sort_indexed(&event, profile_id);
                }
            }
            events.push(event);
        }
        let stored = if let Ok(mut store) = self.store.lock() {
            store.usage_events().record_batch(&events)
        } else {
            self.requeue_usage_events(pending, reported, "initialization");
            return;
        };
        if stored.is_err() {
            self.requeue_usage_events(pending, reported, "persistence");
        } else {
            self.usage_flush_failures.store(0, Ordering::Relaxed);
        }
    }

    /// Re-prepends a failed batch to the FRONT of the bounded buffer so a later
    /// flush retries it. Events are counted as dropped only after repeated
    /// failures or when the bounded buffer cannot hold them; a transient busy
    /// store therefore loses nothing and the caller is never blocked.
    fn requeue_usage_events(
        &self,
        pending: Vec<BufferedUsageEvent>,
        reported: u64,
        error_kind: &str,
    ) {
        let failures = self.usage_flush_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= MAX_USAGE_FLUSH_ATTEMPTS {
            self.usage_dropped.fetch_add(reported, Ordering::Relaxed);
            tracing::error!(
                event = "usage_flush",
                phase = "end",
                outcome = "failure",
                error_kind,
                pending_events = reported,
                failures
            );
            return;
        }
        if let Ok(mut buffer) = self.usage_buffer.lock() {
            if buffer.len() + pending.len() <= MAX_USAGE_BUFFER_EVENTS {
                for item in pending.into_iter().rev() {
                    buffer.push_front(item);
                }
            } else {
                // Requeuing would exceed the bound: keep the newest events of
                // the batch, drop the overflow, and count it as dropped.
                let overflow = buffer.len() + pending.len() - MAX_USAGE_BUFFER_EVENTS;
                self.usage_dropped.fetch_add(
                    u64::try_from(overflow).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
                let keep = pending.len() - overflow;
                for item in pending.into_iter().rev().take(keep) {
                    buffer.push_front(item);
                }
            }
        } else {
            self.usage_dropped.fetch_add(reported, Ordering::Relaxed);
        }
        tracing::error!(
            event = "usage_flush",
            phase = "end",
            outcome = "failure",
            error_kind,
            pending_events = reported,
            failures
        );
    }

    /// Resolves a profile display name for usage enrichment, memo-first so
    /// the browse path never pays for it (resolution happens at flush time).
    fn resolve_profile_name(&self, profile_id: &str) -> Option<String> {
        if let Some(cached) = self
            .profile_name_memo
            .lock()
            .ok()
            .and_then(|memo| memo.get(profile_id).cloned())
        {
            return cached;
        }
        let name: Option<String> = self
            .store
            .lock()
            .ok()
            .and_then(|mut store| {
                store
                    .connection_profiles()
                    .read(&ConnectionProfileId::new(profile_id))
                    .ok()
            })
            .flatten()
            .map(|profile| profile.name().to_owned());
        if let Ok(mut memo) = self.profile_name_memo.lock() {
            memo.insert(profile_id.to_owned(), name.clone());
        }
        name
    }

    /// Resolves whether the logged sort column carries an index, from the
    /// durable schema cache only — no network, and only at flush time.
    fn cached_sort_indexed(&self, event: &UsageEvent, profile_id: &str) -> Option<bool> {
        let (Some(database), Some(table), Some(sort_column)) =
            (&event.database_name, &event.table_name, &event.sort_column)
        else {
            return None;
        };
        self.read_cached_columns(profile_id, database, table)
            .ok()
            .flatten()
            .and_then(|columns| {
                columns
                    .iter()
                    .find(|column| column.name == *sort_column)
                    .map(|column| !column.column_key.is_empty())
            })
    }

    /// Renders the exact bounded browse SQL for usage analysis. Pure and
    /// network-free; returns `None` when columns are not cached or while the
    /// temporary raw-SQL flag is off.
    fn browse_sql_for_usage(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: &TableBrowseInput,
    ) -> Option<String> {
        if !USAGE_LOG_RAW_SQL {
            return None;
        }
        let columns = self
            .read_cached_columns(profile_id, database, table)
            .ok()
            .flatten()?;
        render_page_sql(database, table, &columns, &browse_request(input.clone())).ok()
    }

    /// Records the diagnostics signal and usage event for one retained-page hit.
    fn record_browse_hit(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: &TableBrowseInput,
        page: &TablePageRecord,
        started: Instant,
    ) {
        tracing::debug!(
            event = "table_page_cache",
            outcome = "hit",
            elapsed_us = elapsed_us(started),
            cells = page.row_count.saturating_mul(page.column_count)
        );
        self.diagnostics.record_signal(
            "table_page_cache",
            Some(database),
            Some(table),
            ConnectorDiagnosticOutcome::Success,
            ConnectorDiagnosticDetails {
                cache_state: Some(ConnectorDiagnosticCacheState::Hit),
                rows: Some(u64::from(page.row_count)),
                columns: Some(u64::from(page.column_count)),
                ..ConnectorDiagnosticDetails::default()
            },
        );
        self.buffer_usage(Self::browse_usage_event(
            profile_id,
            database,
            table,
            input,
            false,
            true,
            page.effective_sort.as_ref(),
            None,
            Some(elapsed_ms_u64(started)),
        ));
    }

    /// Records usage for one successful cache-miss browse: commit-granularity
    /// flow transitions (table open, filter apply/clear, sort apply) plus the
    /// browse event with analyst-approved context.
    #[allow(clippy::too_many_arguments)]
    fn record_browse_miss(
        &self,
        profile_id: &str,
        database: &str,
        table: &str,
        input: &TableBrowseInput,
        refresh: bool,
        prior: Option<&TableBrowseInput>,
        page: &TablePageRecord,
        duration_ms: u64,
    ) {
        for kind in usage_transition_kinds(prior, input) {
            let observed = now_unix_seconds();
            let mut transition = UsageEvent::minimal(observed, kind);
            transition.database_name = Some(database.to_owned());
            transition.table_name = Some(table.to_owned());
            transition.duration_ms = Some(duration_ms);
            if kind == UsageEventKind::FilterApply {
                transition.filter_count =
                    Some(u32::try_from(input.filters.len()).unwrap_or(u32::MAX));
                transition.filter_summary = Some(filter_summary_json(&input.filters));
            }
            self.buffer_usage(BufferedUsageEvent {
                event: transition,
                profile_id: Some(profile_id.to_owned()),
            });
        }
        let sql_text = self.browse_sql_for_usage(profile_id, database, table, input);
        self.buffer_usage(Self::browse_usage_event(
            profile_id,
            database,
            table,
            input,
            refresh,
            false,
            page.effective_sort.as_ref(),
            sql_text,
            Some(duration_ms),
        ));
    }

    /// Builds the per-browse usage event shared by the cache-hit and
    /// cache-miss paths: buckets and counts only, plus analyst-approved
    /// context. Filter and cell values are never read here.
    #[allow(clippy::too_many_arguments)]
    fn browse_usage_event(
        profile_id: &str,
        database: &str,
        table: &str,
        input: &TableBrowseInput,
        refresh: bool,
        cache_hit: bool,
        effective_sort: Option<&TableSortInput>,
        sql_text: Option<String>,
        duration_ms: Option<u64>,
    ) -> BufferedUsageEvent {
        let page_size = browse_page_size_value(input.page_size);
        BufferedUsageEvent {
            event: UsageEvent {
                recorded_at: now_unix_seconds(),
                kind: UsageEventKind::BrowsePage,
                offset_bucket: Some(offset_bucket(input.offset, page_size)),
                page_size: Some(page_size),
                filter_count: Some(u32::try_from(input.filters.len()).unwrap_or(u32::MAX)),
                has_explicit_sort: Some(input.sort.is_some()),
                refresh: Some(refresh),
                cache_hit: Some(cache_hit),
                tab_count: None,
                duration_ms,
                profile_name: None,
                database_name: Some(database.to_owned()),
                table_name: Some(table.to_owned()),
                sort_column: effective_sort.map(|sort| sort.column.clone()),
                sort_indexed: None,
                limit_value: Some(u64::from(page_size)),
                offset_value: Some(input.offset),
                filter_summary: Some(filter_summary_json(&input.filters)),
                sql_text,
            },
            profile_id: Some(profile_id.to_owned()),
        }
    }
}

fn profile_from_input(input: &ConnectionProfileInput) -> Result<ConnectionProfile, ExplorerError> {
    validate_profile_id(&input.id)?;
    if input.name.trim().is_empty()
        || input.name.len() > 256
        || input.username.len() > 256
        || !engine_fields_are_valid(input)
        || input
            .folder
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 128)
        || input
            .default_database
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 64)
    {
        return Err(ExplorerError::InvalidProfile);
    }
    let folder = input
        .folder
        .clone()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    match input.engine {
        ProfileEngine::MySql => Ok(ConnectionProfile::new_with_folder(
            ConnectionProfileId::new(&input.id),
            input.name.trim(),
            input.host.trim(),
            input.port,
            input.username.trim(),
            access_mode_from_ffi(input.access_mode),
            tls_mode_from_ffi(input.tls_mode),
            input
                .default_database
                .clone()
                .filter(|value| !value.is_empty()),
            folder,
        )),
        // D1 has no transport settings, so the TLS field from the form is
        // intentionally ignored; access mode is honored like any profile because
        // D1 writes run through the wrangler CLI on the user's own login.
        ProfileEngine::D1 => Ok(ConnectionProfile::new_d1(
            ConnectionProfileId::new(&input.id),
            input.name.trim(),
            input.default_database.clone().unwrap_or_default(),
            input
                .d1_account_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            access_mode_from_ffi(input.access_mode),
            folder,
        )),
    }
}

/// Host/port are required only for `MySQL`; a D1 profile needs its database name.
fn engine_fields_are_valid(input: &ConnectionProfileInput) -> bool {
    match input.engine {
        ProfileEngine::MySql => {
            !input.host.trim().is_empty() && input.port != 0 && input.host.len() <= 255
        }
        ProfileEngine::D1 => input
            .default_database
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
    }
}

/// Everything needed to open a profile's explorer, resolved from a saved or draft profile.
enum ProfileTarget {
    MySql(ConnectionConfig),
    D1 {
        database: String,
        account_id: Option<String>,
        access_mode: AccessMode,
    },
}

impl ProfileTarget {
    fn resolve(
        profile: &ConnectionProfile,
        password: String,
        connect_timeout_secs: Option<u32>,
        query_timeout_secs: Option<u32>,
    ) -> Result<Self, ExplorerError> {
        match profile.engine() {
            ConnectionEngine::MySql => Ok(Self::MySql(ConnectionConfig {
                host: profile.host().to_owned(),
                port: profile.port(),
                username: profile.username().to_owned(),
                password,
                access_mode: profile.access_mode(),
                tls_mode: profile.tls_mode(),
                connect_timeout_secs,
                query_timeout_secs,
            })),
            ConnectionEngine::D1 => Ok(Self::D1 {
                database: profile
                    .default_database()
                    .ok_or(ExplorerError::InvalidProfile)?
                    .to_owned(),
                account_id: profile.d1_account_id().map(ToOwned::to_owned),
                access_mode: profile.access_mode(),
            }),
        }
    }
}

/// Builds a `wrangler`-backed explorer. No network connection is opened here:
/// each D1 operation is a `wrangler` invocation, so failures surface on first use.
fn d1_profile_explorer(
    database: String,
    account_id: Option<String>,
    access_mode: AccessMode,
) -> ProfileExplorer {
    let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
    let working_dir = d1_working_dir(&home);
    // A missing working directory makes every spawn fail before wrangler starts.
    fs::create_dir_all(&working_dir).ok();
    ProfileExplorer::D1(
        D1Explorer::new(locate_wrangler(&home, None), database, account_id)
            .with_access_mode(access_mode)
            .with_search_path(d1_search_path(&home))
            .with_working_dir(working_dir),
    )
}

async fn open_pool_explorer(
    target: ProfileTarget,
    diagnostics: Arc<DiagnosticsRecorder>,
) -> Result<ProfileExplorer, ConnectorError> {
    match target {
        ProfileTarget::MySql(config) => {
            MySqlExplorer::connect_with_diagnostics(&config, diagnostics)
                .await
                .map(ProfileExplorer::MySql)
        }
        ProfileTarget::D1 {
            database,
            account_id,
            access_mode,
        } => Ok(d1_profile_explorer(database, account_id, access_mode)),
    }
}

/// Shared connection check: the engine answers, and the default database (if
/// any) exists.
async fn verify_profile_connection(
    explorer: &ProfileExplorer,
    default_database: Option<&str>,
) -> Result<(), ExplorerError> {
    explorer
        .test_connection()
        .await
        .map_err(|error| map_connection_error(&error))?;
    if let Some(database) = default_database {
        let resolved = explorer
            .resolve_database(database)
            .await
            .map_err(|error| map_connector_error(&error))?;
        if resolved.is_none() {
            return Err(ExplorerError::Explorer);
        }
    }
    Ok(())
}

fn validate_profile_id(profile_id: &str) -> Result<(), ExplorerError> {
    if profile_id.is_empty() || profile_id.len() > 128 || profile_id.contains('\0') {
        Err(ExplorerError::InvalidProfile)
    } else {
        Ok(())
    }
}

fn validate_session_id(session_id: &str) -> Result<(), ExplorerError> {
    if session_id.is_empty() || session_id.len() > 128 || session_id.contains('\0') {
        Err(ExplorerError::InvalidProfile)
    } else {
        Ok(())
    }
}

const MAX_APP_SETTING_KEY_BYTES: usize = 128;
const MAX_APP_SETTING_VALUE_BYTES: usize = 64 * 1024;

fn validate_app_setting(key: &str, value: Option<&str>) -> Result<(), ExplorerError> {
    if key.is_empty() || key.len() > MAX_APP_SETTING_KEY_BYTES || key.contains('\0') {
        return Err(ExplorerError::InvalidProfile);
    }
    if let Some(value) = value {
        if value.len() > MAX_APP_SETTING_VALUE_BYTES || value.contains('\0') {
            return Err(ExplorerError::InvalidProfile);
        }
    }
    Ok(())
}

fn validate_database_name(database: &str) -> Result<(), ExplorerError> {
    if database.is_empty()
        || database.len() > 64
        || database.contains('\0')
        || database.trim() != database
    {
        Err(ExplorerError::InvalidProfile)
    } else {
        Ok(())
    }
}

fn validate_table_name(table: &str) -> Result<(), ExplorerError> {
    if table.is_empty() || table.len() > 64 || table.contains('\0') || table.trim() != table {
        Err(ExplorerError::InvalidProfile)
    } else {
        Ok(())
    }
}

fn profile_record(profile: &ConnectionProfile) -> ConnectionProfileRecord {
    ConnectionProfileRecord {
        id: profile.id().as_str().to_owned(),
        name: profile.name().to_owned(),
        host: profile.host().to_owned(),
        port: profile.port(),
        username: profile.username().to_owned(),
        access_mode: access_mode_to_ffi(profile.access_mode()),
        tls_mode: tls_mode_to_ffi(profile.tls_mode()),
        default_database: profile.default_database().map(ToOwned::to_owned),
        folder: profile.folder().map(ToOwned::to_owned),
        engine: profile_engine_to_ffi(profile.engine()),
        d1_account_id: profile.d1_account_id().map(ToOwned::to_owned),
    }
}

const fn profile_engine_to_ffi(value: ConnectionEngine) -> ProfileEngine {
    match value {
        ConnectionEngine::MySql => ProfileEngine::MySql,
        ConnectionEngine::D1 => ProfileEngine::D1,
    }
}

fn recent_quick_connect_record(destination: RecentQuickConnect) -> RecentQuickConnectRecord {
    RecentQuickConnectRecord {
        profile_id: destination.profile_id.as_str().to_owned(),
        database_name: destination.database_name,
        table_name: destination.table_name,
    }
}

fn recent_visited_table_record(destination: RecentVisitedTable) -> RecentVisitedTableRecord {
    RecentVisitedTableRecord {
        profile_id: destination.profile_id.as_str().to_owned(),
        database_name: destination.database_name,
        table_name: destination.table_name,
    }
}

fn column_record(column: ColumnDescription) -> TableColumnRecord {
    TableColumnRecord {
        name: column.name,
        data_type: column.data_type,
        nullable: column.nullable,
        column_key: column.column_key,
        is_auto_increment: column.is_auto_increment,
    }
}

fn table_overview_record(overview: TableOverview) -> TableOverviewRecord {
    TableOverviewRecord {
        columns: overview.columns.into_iter().map(column_record).collect(),
        indexes: overview
            .indexes
            .into_iter()
            .map(table_index_record)
            .collect(),
        stats: table_stats_record(overview.stats),
    }
}

fn table_index_record(index: TableIndexDescription) -> TableIndexRecord {
    TableIndexRecord {
        name: index.name,
        columns: index.columns,
        is_unique: index.is_unique,
        is_primary: index.is_primary,
        index_type: index.index_type,
        cardinality: index.cardinality,
    }
}

fn table_stats_record(stats: TableStats) -> TableStatsRecord {
    TableStatsRecord {
        engine: stats.engine,
        collation: stats.collation,
        comment: stats.comment,
        estimated_rows: stats.estimated_rows,
        data_length: stats.data_length,
        index_length: stats.index_length,
        created_at: stats.created_at,
        updated_at: stats.updated_at,
        data_free: stats.data_free,
        avg_row_length: stats.avg_row_length,
        row_format: stats.row_format,
        charset: stats.charset,
        auto_increment_next: stats.auto_increment_next,
    }
}

fn cached_column_from_description(column: &ColumnDescription) -> CachedColumn {
    CachedColumn {
        name: column.name.clone(),
        data_type: column.data_type.clone(),
        nullable: column.nullable,
        column_key: column.column_key.clone(),
        is_auto_increment: column.is_auto_increment,
    }
}
fn cached_table_index(index: &TableIndexDescription) -> CachedTableIndex {
    CachedTableIndex {
        name: index.name.clone(),
        columns: index.columns.clone(),
        is_unique: index.is_unique,
        is_primary: index.is_primary,
        index_type: index.index_type.clone(),
        cardinality: index.cardinality,
    }
}

fn cached_table_stats(stats: &TableStats) -> CachedTableStats {
    CachedTableStats {
        engine: stats.engine.clone(),
        collation: stats.collation.clone(),
        comment: stats.comment.clone(),
        estimated_rows: stats.estimated_rows,
        data_length: stats.data_length,
        index_length: stats.index_length,
        created_at: stats.created_at.clone(),
        updated_at: stats.updated_at.clone(),
        data_free: stats.data_free,
        avg_row_length: stats.avg_row_length,
        row_format: stats.row_format.clone(),
        auto_increment_next: stats.auto_increment_next,
        charset: stats.charset.clone(),
    }
}

fn column_description_from_cached(column: CachedColumn) -> ColumnDescription {
    ColumnDescription {
        name: column.name,
        data_type: column.data_type,
        nullable: column.nullable,
        column_key: column.column_key,
        is_auto_increment: column.is_auto_increment,
    }
}

fn column_description_from_record(column: TableColumnRecord) -> ColumnDescription {
    ColumnDescription {
        name: column.name,
        data_type: column.data_type,
        nullable: column.nullable,
        column_key: column.column_key,
        is_auto_increment: column.is_auto_increment,
    }
}

fn table_sort_from_input(sort: TableSortInput) -> TableSort {
    TableSort {
        column: sort.column,
        direction: match sort.direction {
            TableSortDirection::Ascending => SortDirection::Ascending,
            TableSortDirection::Descending => SortDirection::Descending,
        },
    }
}

fn table_sort_record(sort: TableSort) -> TableSortInput {
    TableSortInput {
        column: sort.column,
        direction: match sort.direction {
            SortDirection::Ascending => TableSortDirection::Ascending,
            SortDirection::Descending => TableSortDirection::Descending,
        },
    }
}

fn table_filter_operator(operator: TableFilterOperator) -> FilterOperator {
    match operator {
        TableFilterOperator::Contains => FilterOperator::Contains,
        TableFilterOperator::DoesNotContain => FilterOperator::DoesNotContain,
        TableFilterOperator::StartsWith => FilterOperator::StartsWith,
        TableFilterOperator::DoesNotStartWith => FilterOperator::DoesNotStartWith,
        TableFilterOperator::EndsWith => FilterOperator::EndsWith,
        TableFilterOperator::DoesNotEndWith => FilterOperator::DoesNotEndWith,
        TableFilterOperator::MatchesRegex => FilterOperator::MatchesRegex,
        TableFilterOperator::DoesNotMatchRegex => FilterOperator::DoesNotMatchRegex,
        TableFilterOperator::Equal => FilterOperator::Equal,
        TableFilterOperator::NotEqual => FilterOperator::NotEqual,
        TableFilterOperator::In => FilterOperator::In,
        TableFilterOperator::NotIn => FilterOperator::NotIn,
        TableFilterOperator::GreaterThan => FilterOperator::GreaterThan,
        TableFilterOperator::GreaterOrEqual => FilterOperator::GreaterOrEqual,
        TableFilterOperator::LessThan => FilterOperator::LessThan,
        TableFilterOperator::LessOrEqual => FilterOperator::LessOrEqual,
        TableFilterOperator::Between => FilterOperator::Between,
        TableFilterOperator::NotBetween => FilterOperator::NotBetween,
        TableFilterOperator::IsEmpty => FilterOperator::IsEmpty,
        TableFilterOperator::IsNotEmpty => FilterOperator::IsNotEmpty,
        TableFilterOperator::IsTrue => FilterOperator::IsTrue,
        TableFilterOperator::IsFalse => FilterOperator::IsFalse,
        TableFilterOperator::JsonContains => FilterOperator::JsonContains,
        TableFilterOperator::JsonDoesNotContain => FilterOperator::JsonDoesNotContain,
        TableFilterOperator::HasJsonPath => FilterOperator::HasJsonPath,
        TableFilterOperator::DoesNotHaveJsonPath => FilterOperator::DoesNotHaveJsonPath,
        TableFilterOperator::IsNull => FilterOperator::IsNull,
        TableFilterOperator::IsNotNull => FilterOperator::IsNotNull,
    }
}

fn filter_operator_record(operator: FilterOperator) -> TableFilterOperator {
    match operator {
        FilterOperator::Contains => TableFilterOperator::Contains,
        FilterOperator::DoesNotContain => TableFilterOperator::DoesNotContain,
        FilterOperator::StartsWith => TableFilterOperator::StartsWith,
        FilterOperator::DoesNotStartWith => TableFilterOperator::DoesNotStartWith,
        FilterOperator::EndsWith => TableFilterOperator::EndsWith,
        FilterOperator::DoesNotEndWith => TableFilterOperator::DoesNotEndWith,
        FilterOperator::MatchesRegex => TableFilterOperator::MatchesRegex,
        FilterOperator::DoesNotMatchRegex => TableFilterOperator::DoesNotMatchRegex,
        FilterOperator::Equal => TableFilterOperator::Equal,
        FilterOperator::NotEqual => TableFilterOperator::NotEqual,
        FilterOperator::In => TableFilterOperator::In,
        FilterOperator::NotIn => TableFilterOperator::NotIn,
        FilterOperator::GreaterThan => TableFilterOperator::GreaterThan,
        FilterOperator::GreaterOrEqual => TableFilterOperator::GreaterOrEqual,
        FilterOperator::LessThan => TableFilterOperator::LessThan,
        FilterOperator::LessOrEqual => TableFilterOperator::LessOrEqual,
        FilterOperator::Between => TableFilterOperator::Between,
        FilterOperator::NotBetween => TableFilterOperator::NotBetween,
        FilterOperator::IsEmpty => TableFilterOperator::IsEmpty,
        FilterOperator::IsNotEmpty => TableFilterOperator::IsNotEmpty,
        FilterOperator::IsTrue => TableFilterOperator::IsTrue,
        FilterOperator::IsFalse => TableFilterOperator::IsFalse,
        FilterOperator::JsonContains => TableFilterOperator::JsonContains,
        FilterOperator::JsonDoesNotContain => TableFilterOperator::JsonDoesNotContain,
        FilterOperator::HasJsonPath => TableFilterOperator::HasJsonPath,
        FilterOperator::DoesNotHaveJsonPath => TableFilterOperator::DoesNotHaveJsonPath,
        FilterOperator::IsNull => TableFilterOperator::IsNull,
        FilterOperator::IsNotNull => TableFilterOperator::IsNotNull,
    }
}

fn table_filter_from_input(filter: TableFilterInput) -> TableFilter {
    TableFilter {
        column: filter.column,
        operator: table_filter_operator(filter.operator),
        value: filter.value,
        second_value: filter.second_value,
    }
}

fn table_filter_record(filter: TableFilter) -> TableFilterInput {
    TableFilterInput {
        column: filter.column,
        operator: filter_operator_record(filter.operator),
        value: filter.value,
        second_value: filter.second_value,
    }
}

fn table_browse_preference_record(
    preference: &TableBrowsePreference,
) -> TableBrowsePreferenceRecord {
    TableBrowsePreferenceRecord {
        filters: preference
            .filters()
            .iter()
            .cloned()
            .map(table_filter_record)
            .collect(),
        sort: preference.sort().cloned().map(table_sort_record),
    }
}

fn export_request(input: TableExportInput) -> TableExportRequest {
    TableExportRequest {
        after_primary_key: input.after_primary_key.map(|cursor| {
            cursor
                .into_iter()
                .map(|value| PrimaryKeyValue {
                    column: value.column,
                    value: value.value,
                })
                .collect()
        }),
        offset: input.offset,
        page_size: input.page_size,
    }
}

fn browse_request(input: TableBrowseInput) -> TableBrowseRequest {
    TableBrowseRequest {
        offset: input.offset,
        page_size: match input.page_size {
            BrowsePageSize::TwentyFive => 25,
            BrowsePageSize::Fifty => 50,
            BrowsePageSize::OneHundred => 100,
            BrowsePageSize::TwoHundred => 200,
        },
        sort: input.sort.map(table_sort_from_input),
        filters: input
            .filters
            .into_iter()
            .map(|filter| TableFilter {
                column: filter.column,
                operator: table_filter_operator(filter.operator),
                value: filter.value,
                second_value: filter.second_value,
            })
            .collect(),
        default_sort: input.default_sort.map(table_sort_from_input),
    }
}

fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Buckets a raw browse offset: 0 is the first page, anything within one
/// page size is page 2, anything beyond is deeper pagination.
fn offset_bucket(offset: u64, page_size: u32) -> u8 {
    if offset == 0 {
        0
    } else if offset <= u64::from(page_size) {
        1
    } else {
        2
    }
}

fn browse_page_size_value(size: BrowsePageSize) -> u32 {
    match size {
        BrowsePageSize::TwentyFive => 25,
        BrowsePageSize::Fifty => 50,
        BrowsePageSize::OneHundred => 100,
        BrowsePageSize::TwoHundred => 200,
    }
}

/// Derives commit-granularity flow transitions by diffing the previously
/// stored browse request against the new one. Draft keystrokes never reach
/// this path: only committed requests that issued a query are compared.
fn usage_transition_kinds(
    prior: Option<&TableBrowseInput>,
    next: &TableBrowseInput,
) -> Vec<UsageEventKind> {
    let Some(prior) = prior else {
        return vec![UsageEventKind::TableOpen];
    };
    let mut kinds = Vec::new();
    match (prior.filters.is_empty(), next.filters.is_empty()) {
        (true, false) => kinds.push(UsageEventKind::FilterApply),
        (false, true) => kinds.push(UsageEventKind::FilterClear),
        _ => {}
    }
    if prior.sort != next.sort && next.sort.is_some() {
        kinds.push(UsageEventKind::SortApply);
    }
    kinds
}

fn filter_operator_name(operator: TableFilterOperator) -> &'static str {
    match operator {
        TableFilterOperator::Contains => "Contains",
        TableFilterOperator::DoesNotContain => "DoesNotContain",
        TableFilterOperator::StartsWith => "StartsWith",
        TableFilterOperator::DoesNotStartWith => "DoesNotStartWith",
        TableFilterOperator::EndsWith => "EndsWith",
        TableFilterOperator::DoesNotEndWith => "DoesNotEndWith",
        TableFilterOperator::MatchesRegex => "MatchesRegex",
        TableFilterOperator::DoesNotMatchRegex => "DoesNotMatchRegex",
        TableFilterOperator::Equal => "Equal",
        TableFilterOperator::NotEqual => "NotEqual",
        TableFilterOperator::In => "In",
        TableFilterOperator::NotIn => "NotIn",
        TableFilterOperator::GreaterThan => "GreaterThan",
        TableFilterOperator::GreaterOrEqual => "GreaterOrEqual",
        TableFilterOperator::LessThan => "LessThan",
        TableFilterOperator::LessOrEqual => "LessOrEqual",
        TableFilterOperator::Between => "Between",
        TableFilterOperator::NotBetween => "NotBetween",
        TableFilterOperator::IsEmpty => "IsEmpty",
        TableFilterOperator::IsNotEmpty => "IsNotEmpty",
        TableFilterOperator::IsTrue => "IsTrue",
        TableFilterOperator::IsFalse => "IsFalse",
        TableFilterOperator::JsonContains => "JsonContains",
        TableFilterOperator::JsonDoesNotContain => "JsonDoesNotContain",
        TableFilterOperator::HasJsonPath => "HasJsonPath",
        TableFilterOperator::DoesNotHaveJsonPath => "DoesNotHaveJsonPath",
        TableFilterOperator::IsNull => "IsNull",
        TableFilterOperator::IsNotNull => "IsNotNull",
    }
}

fn push_escaped_json(target: &mut String, value: &str) {
    for character in value.chars() {
        match character {
            '"' => target.push_str("\\\""),
            '\\' => target.push_str("\\\\"),
            character if (character as u32) < 0x20 => {
                let _ =
                    std::fmt::Write::write_fmt(target, format_args!("\\u{:04x}", character as u32));
            }
            character => target.push(character),
        }
    }
}

/// Summarizes committed filters as JSON column/operator descriptors with a
/// has-value bit. Values are deliberately never read here.
/// Whole milliseconds since `started`, clamped to the usage schema's bound.
fn elapsed_ms_u64(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .min(3_600_000)
}

fn filter_summary_json(filters: &[TableFilterInput]) -> String {
    let mut summary = String::from("[");
    for (index, filter) in filters.iter().enumerate() {
        if index > 0 {
            summary.push(',');
        }
        summary.push_str("{\"c\":\"");
        push_escaped_json(&mut summary, &filter.column);
        summary.push_str("\",\"o\":\"");
        summary.push_str(filter_operator_name(filter.operator));
        summary.push_str("\",\"v\":");
        summary.push_str(if filter.value.is_some() || filter.second_value.is_some() {
            "true"
        } else {
            "false"
        });
        summary.push('}');
    }
    summary.push(']');
    summary
}

fn truncate_to(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

/// Truncates every free-text usage field to its durable cap so batch inserts
/// cannot fail validation. Credentials, hosts, ports, and values are not
/// representable in the event type and need no handling here.
fn sanitize_usage_event(event: &mut UsageEvent) {
    if let Some(name) = event.profile_name.as_deref() {
        event.profile_name = Some(truncate_to(name, 256));
    }
    if let Some(name) = event.database_name.as_deref() {
        event.database_name = Some(truncate_to(name, 64));
    }
    if let Some(name) = event.table_name.as_deref() {
        event.table_name = Some(truncate_to(name, 64));
    }
    if let Some(column) = event.sort_column.as_deref() {
        event.sort_column = Some(truncate_to(column, 64));
    }
    if let Some(summary) = event.filter_summary.as_deref() {
        event.filter_summary = Some(truncate_to(summary, 4096));
    }
    if let Some(sql) = event.sql_text.as_deref() {
        event.sql_text = Some(truncate_to(sql, 8192));
    }
}

fn cell_update_request(input: CellUpdateInput) -> CellUpdateRequest {
    CellUpdateRequest {
        target_column: input.target_column,
        primary_key_values: input
            .primary_key_values
            .into_iter()
            .map(|value| PrimaryKeyValue {
                column: value.column,
                value: value.value,
            })
            .collect(),
        new_value: input.new_value,
    }
}

fn cell_read_request(input: CellReadInput) -> CellReadRequest {
    CellReadRequest {
        target_column: input.target_column,
        primary_key_values: input
            .primary_key_values
            .into_iter()
            .map(|value| PrimaryKeyValue {
                column: value.column,
                value: value.value,
            })
            .collect(),
    }
}

fn row_delete_request(input: RowDeleteInput) -> RowDeleteRequest {
    RowDeleteRequest {
        rows: input
            .rows
            .into_iter()
            .map(|row| {
                row.primary_key_values
                    .into_iter()
                    .map(|value| PrimaryKeyValue {
                        column: value.column,
                        value: value.value,
                    })
                    .collect()
            })
            .collect(),
    }
}

/// Reinterprets an unsigned value's 64 bits as the signed wire slot. This is
/// a bit-level reinterpretation, not a numeric conversion: the sign bit is part
/// of the payload, so it must not be checked, masked, or saturated.
fn unsigned_to_wire_bits(value: u64) -> i64 {
    i64::from_be_bytes(value.to_be_bytes())
}

/// Inverse of [`unsigned_to_wire_bits`], used by the tests that prove the
/// round trip preserves every `u64`.
#[cfg(test)]
fn unsigned_from_wire_bits(wire: i64) -> u64 {
    u64::from_be_bytes(wire.to_be_bytes())
}

/// Converts the Rust-only wire cursor into the connector's cursor type.
fn keyset_domain_cursor(cursor: Option<&[PrimaryKeyValueInput]>) -> Option<Vec<PrimaryKeyValue>> {
    cursor.map(|values| {
        values
            .iter()
            .map(|value| PrimaryKeyValue {
                column: value.column.clone(),
                value: value.value.clone(),
            })
            .collect()
    })
}

/// Lowers a connector keyset page to the Rust-only FFI record.
fn keyset_browse_page_record(
    page: KeysetBrowsePage,
    pool_reused: bool,
    connection_ms: u64,
) -> KeysetBrowsePageRecord {
    KeysetBrowsePageRecord {
        page: table_page_record(page.page, pool_reused, connection_ms),
        next_primary_key: page.next_primary_key.map(|values| {
            values
                .into_iter()
                .map(|value| PrimaryKeyValueInput {
                    column: value.column,
                    value: value.value,
                })
                .collect()
        }),
    }
}

fn table_page_record(page: TablePage, pool_reused: bool, connection_ms: u64) -> TablePageRecord {
    let started = Instant::now();
    let row_count = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
    let column_count = u32::try_from(page.columns.len()).unwrap_or(u32::MAX);
    let schema_generation = table_schema_generation(&page.columns);
    let column_chunks = column_chunks(page.rows);
    let record = TablePageRecord {
        columns: Some(page.columns.into_iter().map(column_record).collect()),
        column_chunks,
        offset: page.offset,
        page_size: page.page_size,
        has_more: page.has_more,
        connection_acquire_ms: connection_ms.saturating_add(page.metrics.connection_acquire_ms),
        metadata_ms: page.metrics.metadata_ms,
        query_decode_ms: page.metrics.query_decode_ms,
        pool_reused,
        row_count,
        column_count,
        schema_generation,
        effective_sort: page.effective_sort.map(table_sort_record),
    };
    tracing::debug!(
        event = "ffi_record_built",
        phase = "end",
        elapsed_us = elapsed_us(started),
        cells = row_count.saturating_mul(column_count)
    );
    record
}

fn page_for_known_schema(
    mut page: TablePageRecord,
    known_schema_generation: Option<u64>,
) -> TablePageRecord {
    if known_schema_generation == Some(page.schema_generation) {
        page.columns = None;
    }
    page
}

fn export_page_record(
    page: my_dbms_connectors::TableExportPage,
    pool_reused: bool,
    connection_ms: u64,
) -> TableExportPageRecord {
    let row_count = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
    let column_count = u32::try_from(page.columns.len()).unwrap_or(u32::MAX);
    let schema_generation = table_schema_generation(&page.columns);
    TableExportPageRecord {
        columns: Some(page.columns.into_iter().map(column_record).collect()),
        column_chunks: column_chunks(page.rows),
        page_size: page.page_size,
        has_more: page.has_more,
        next_primary_key: page.next_primary_key.map(|cursor| {
            cursor
                .into_iter()
                .map(|value| PrimaryKeyValueInput {
                    column: value.column,
                    value: value.value,
                })
                .collect()
        }),
        connection_acquire_ms: connection_ms.saturating_add(page.metrics.connection_acquire_ms),
        metadata_ms: page.metrics.metadata_ms,
        query_decode_ms: page.metrics.query_decode_ms,
        pool_reused,
        row_count,
        column_count,
        schema_generation,
    }
}

/// Applies the same known-schema rule as [`page_for_known_schema`] to an
/// export page.
fn export_page_for_known_schema(
    mut page: TableExportPageRecord,
    known_schema_generation: Option<u64>,
) -> TableExportPageRecord {
    if known_schema_generation == Some(page.schema_generation) {
        page.columns = None;
    }
    page
}

/// `Arc::unwrap_or_clone` equivalent that stays within the workspace MSRV.
fn unwrap_or_clone_arc<T: Clone>(arc: Arc<T>) -> T {
    match Arc::try_unwrap(arc) {
        Ok(value) => value,
        Err(arc) => (*arc).clone(),
    }
}

/// Lowers a shared cached page to the owned FFI boundary record, applying the
/// same known-schema rule as [`page_for_known_schema`]. The page is moved out
/// when this is the only remaining reference and cloned otherwise.
fn shared_page_for_known_schema(
    page: Arc<TablePageRecord>,
    known_schema_generation: Option<u64>,
) -> TablePageRecord {
    if known_schema_generation == Some(page.schema_generation) {
        if Arc::strong_count(&page) > 1 {
            // Shared with the cache: skip copying the column metadata the
            // caller already holds.
            return TablePageRecord {
                columns: None,
                column_chunks: page.column_chunks.clone(),
                effective_sort: page.effective_sort.clone(),
                ..*page
            };
        }
        let mut lowered = unwrap_or_clone_arc(page);
        lowered.columns = None;
        return lowered;
    }
    unwrap_or_clone_arc(page)
}

/// Stable FNV-1a-style fingerprint for the schema fields used by the grid.
/// This is an identity token, not a security hash; keeping it deterministic
/// avoids a database round trip or a process-global schema counter.
fn table_schema_generation(columns: &[ColumnDescription]) -> u64 {
    let mut hash = 14_695_981_039_346_656_037_u64;
    for column in columns {
        for value in [
            column.name.as_bytes(),
            column.data_type.as_bytes(),
            column.column_key.as_bytes(),
        ] {
            for byte in value {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(1_099_511_628_211);
            }
            hash ^= 0xff;
            hash = hash.wrapping_mul(1_099_511_628_211);
        }
        hash ^= u64::from(column.nullable);
        hash = hash.wrapping_mul(1_099_511_628_211);
        hash ^= u64::from(column.is_auto_increment);
        hash = hash.wrapping_mul(1_099_511_628_211);
    }
    hash
}

fn column_chunks(rows: Vec<Vec<TableCellValue>>) -> Vec<ColumnChunk> {
    let column_count = rows.first().map_or(0, Vec::len);
    debug_assert!(
        rows.iter().all(|row| row.len() == column_count),
        "every row must carry one value per column"
    );
    let row_count = rows.len();
    let mut builders: Vec<ColumnChunkBuilder> = (0..column_count)
        .map(|_| ColumnChunkBuilder::with_row_capacity(row_count))
        .collect();
    for row in rows {
        for (index, value) in row.into_iter().enumerate() {
            builders[index].push(value);
        }
    }
    builders
        .into_iter()
        .map(ColumnChunkBuilder::finish)
        .collect()
}

#[derive(Default)]
struct ColumnChunkBuilder {
    kind: Option<ColumnKind>,
    row_count_seen: usize,
    null_bitmap: Vec<u8>,
    int64_values: Vec<i64>,
    float64_values: Vec<f64>,
    string_values: Vec<String>,
    binary_values: Vec<Vec<u8>>,
    truncated_bitmap: Vec<u8>,
}

impl ColumnChunkBuilder {
    fn with_row_capacity(row_count: usize) -> Self {
        // The null bitmap needs exactly one bit per row; reserving it up
        // front avoids regrowth while the page streams in. Value vectors stay
        // lazy: exactly one of them is populated per chunk and `NULL` slots
        // are omitted, so their fill is unknowable before the first value.
        let mut builder = Self::default();
        builder.null_bitmap.reserve(row_count.div_ceil(8));
        builder
    }

    fn push(&mut self, value: TableCellValue) {
        let row = self.row_count_seen;
        self.row_count_seen += 1;
        if matches!(value, TableCellValue::Null) {
            self.mark_null(row);
            return;
        }
        let kind = match &value {
            TableCellValue::Boolean(_) => ColumnKind::Boolean,
            TableCellValue::SignedInteger(_) => ColumnKind::SignedInteger,
            TableCellValue::UnsignedInteger(_) => ColumnKind::UnsignedInteger,
            TableCellValue::FloatingPoint(_) => ColumnKind::FloatingPoint,
            TableCellValue::Decimal(_) => ColumnKind::Decimal,
            TableCellValue::Text { .. } => ColumnKind::Text,
            TableCellValue::Bytes { .. } => ColumnKind::Bytes,
            TableCellValue::Date(_) => ColumnKind::Date,
            TableCellValue::DateTime(_) => ColumnKind::DateTime,
            TableCellValue::Time(_) => ColumnKind::Time,
            TableCellValue::Json { .. } => ColumnKind::Json,
            TableCellValue::Null => unreachable!(),
        };
        debug_assert!(
            self.kind.map_or(true, |existing| existing == kind),
            "one column must transfer exactly one typed value vector"
        );
        self.kind = Some(kind);
        match value {
            TableCellValue::Boolean(inner) => self.int64_values.push(i64::from(inner)),
            TableCellValue::SignedInteger(inner) => self.int64_values.push(inner),
            // The wire slot is `i64`, but a `BIGINT UNSIGNED` column reaches
            // almost twice `i64::MAX`. Saturating here would report every such
            // value as the same number, and when the column is the primary key
            // that turns a copy, a filter, and an edit into a wrong-row
            // operation. The bits travel unchanged, reinterpreted rather than
            // converted, and the Swift side reads them back as
            // `UInt64(bitPattern:)`.
            TableCellValue::UnsignedInteger(inner) => {
                let wire: i64 = unsigned_to_wire_bits(inner);
                self.int64_values.push(wire);
            }
            TableCellValue::FloatingPoint(inner) => self.float64_values.push(inner),
            TableCellValue::Decimal(inner)
            | TableCellValue::Date(inner)
            | TableCellValue::DateTime(inner)
            | TableCellValue::Time(inner) => self.string_values.push(inner),
            TableCellValue::Text {
                value: inner,
                truncated,
            }
            | TableCellValue::Json {
                value: inner,
                truncated,
            } => {
                if truncated {
                    self.mark_truncated(self.string_values.len());
                }
                self.string_values.push(inner);
            }
            TableCellValue::Bytes {
                value: inner,
                truncated,
            } => {
                if truncated {
                    self.mark_truncated(self.binary_values.len());
                }
                self.binary_values.push(inner);
            }
            TableCellValue::Null => unreachable!(),
        }
    }

    fn finish(mut self) -> ColumnChunk {
        let kind = self.kind.unwrap_or(ColumnKind::Null);
        debug_assert_eq!(
            self.row_count_seen,
            self.non_null_count() + self.null_count(),
            "chunk must account for every row"
        );
        // A predictable bitmap length lets the Swift side index rows without
        // probing for absent bytes.
        let required_bytes = self.row_count_seen.div_ceil(8);
        while self.null_bitmap.len() < required_bytes {
            self.null_bitmap.push(0);
        }
        ColumnChunk {
            kind,
            null_bitmap: self.null_bitmap,
            int64_values: self.int64_values,
            float64_values: self.float64_values,
            string_values: self.string_values,
            binary_values: self.binary_values,
            truncated_bitmap: self.truncated_bitmap,
        }
    }

    fn non_null_count(&self) -> usize {
        match self.kind {
            Some(ColumnKind::Boolean | ColumnKind::SignedInteger | ColumnKind::UnsignedInteger) => {
                self.int64_values.len()
            }
            Some(ColumnKind::FloatingPoint) => self.float64_values.len(),
            Some(ColumnKind::Bytes) => self.binary_values.len(),
            Some(
                ColumnKind::Decimal
                | ColumnKind::Text
                | ColumnKind::Date
                | ColumnKind::DateTime
                | ColumnKind::Time
                | ColumnKind::Json,
            ) => self.string_values.len(),
            Some(ColumnKind::Null) | None => 0,
        }
    }

    fn null_count(&self) -> usize {
        self.null_bitmap
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }

    fn mark_null(&mut self, row: usize) {
        let slot = row;
        while self.null_bitmap.len() <= slot / 8 {
            self.null_bitmap.push(0);
        }
        self.null_bitmap[slot / 8] |= 1 << (slot % 8);
    }

    fn mark_truncated(&mut self, slot: usize) {
        while self.truncated_bitmap.len() <= slot / 8 {
            self.truncated_bitmap.push(0);
        }
        self.truncated_bitmap[slot / 8] |= 1 << (slot % 8);
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn map_connector_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        ConnectorError::ConnectionFailed { .. } => ExplorerError::Connection,
        _ => ExplorerError::Explorer,
    }
}

fn map_query_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        ConnectorError::ConnectionFailed { .. } => ExplorerError::Connection,
        ConnectorError::InvalidQuery | ConnectorError::BoundExceeded { .. } => {
            ExplorerError::InvalidQuery
        }
        ConnectorError::CellDecode | ConnectorError::TableHasNoColumns => {
            ExplorerError::QueryDecode
        }
        _ => ExplorerError::Explorer,
    }
}

/// An export page is whole rows, so a decode failure is a real failure to read
/// the row rather than a preview that was merely too large to show.
fn map_export_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        ConnectorError::ConnectionFailed { .. } => ExplorerError::Connection,
        ConnectorError::InvalidBrowseRequest | ConnectorError::BoundExceeded { .. } => {
            ExplorerError::InvalidQuery
        }
        ConnectorError::CellDecode | ConnectorError::TableHasNoColumns => {
            ExplorerError::QueryDecode
        }
        _ => ExplorerError::Explorer,
    }
}

fn map_cell_update_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        ConnectorError::ConnectionFailed { .. } => ExplorerError::Connection,
        ConnectorError::ReadOnly => ExplorerError::ReadOnly,
        ConnectorError::InvalidCellUpdate
        | ConnectorError::TableHasNoPrimaryKey
        | ConnectorError::BoundExceeded { .. }
        | ConnectorError::InvalidIdentifier { .. } => ExplorerError::InvalidCellUpdate,
        ConnectorError::RowCountMismatch { .. } => ExplorerError::RowCountMismatch,
        _ => ExplorerError::Explorer,
    }
}

fn map_row_delete_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        ConnectorError::ConnectionFailed { .. } => ExplorerError::Connection,
        ConnectorError::ReadOnly => ExplorerError::ReadOnly,
        ConnectorError::InvalidRowDelete
        | ConnectorError::TableHasNoPrimaryKey
        | ConnectorError::BoundExceeded { .. }
        | ConnectorError::InvalidIdentifier { .. } => ExplorerError::InvalidRowDelete,
        ConnectorError::RowCountMismatch { .. } => ExplorerError::RowCountMismatch,
        _ => ExplorerError::Explorer,
    }
}

fn map_connection_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        _ => ExplorerError::Connection,
    }
}

/// Browse failures worth one retry with a fresh pool and live schema: a
/// broken pooled connection, or a statement the server rejected (usually
/// columns cached before an external schema change). Timeouts, validation,
/// and decode failures are deterministic and must not be retried.
fn is_retryable_browse_error(error: &ConnectorError) -> bool {
    matches!(
        error,
        ConnectorError::ConnectionFailed { .. } | ConnectorError::DatabaseOperation { .. }
    )
}

/// Filters a cached, full database catalog locally: whitespace-separated
/// query tokens must each appear case-insensitively in order ("nor mul"
/// matches `north_multitenant`), names starting with the whole query rank
/// first, then earliest first-token hit, then original catalog order. The
/// result is bounded and truncated the same way live catalog results are.
/// `has_more` also carries forward the cached catalog's own truncation,
/// since a truncated cache cannot rule out further matches beyond what it
/// holds.
fn filter_database_catalog(
    catalog: &CachedDatabaseCatalog,
    search: Option<&str>,
) -> DatabaseCatalogRecord {
    let limit = MAX_LIST_RESULTS as usize;
    let trimmed = search.map(str::trim).filter(|value| !value.is_empty());
    let mut matches: Vec<String> = match trimmed {
        Some(search) => {
            let lowered_query = search.to_lowercase();
            let tokens: Vec<&str> = lowered_query.split_whitespace().collect();
            let mut ranked: Vec<(usize, usize, &str)> = catalog
                .databases
                .iter()
                .enumerate()
                .filter_map(|(index, name)| {
                    catalog_search_rank(name, &tokens, &lowered_query)
                        .map(|rank| (rank, index, name.as_str()))
                })
                .collect();
            ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
            ranked
                .into_iter()
                .map(|(_, _, name)| name.to_owned())
                .collect()
        }
        None => catalog.databases.clone(),
    };
    let has_more = catalog.has_more || matches.len() > limit;
    matches.truncate(limit);
    DatabaseCatalogRecord {
        databases: matches,
        has_more,
    }
}

/// Returns a sort rank (lower sorts first) when every token appears in the
/// lowered name left-to-right, or `None` when any token is missing.
fn catalog_search_rank(lowered_name: &str, tokens: &[&str], lowered_query: &str) -> Option<usize> {
    let mut cursor = 0usize;
    let mut first_index = None;
    for token in tokens {
        let found = lowered_name[cursor..].find(token)?;
        let absolute = cursor + found;
        first_index.get_or_insert(absolute);
        cursor = absolute + token.len();
    }
    let tier = usize::from(!lowered_name.starts_with(lowered_query));
    Some(tier * 1_000_000 + first_index?)
}

fn log_database_catalog_result(
    result: &Result<DatabaseCatalogRecord, ExplorerError>,
    started: Instant,
) {
    match result {
        Ok(catalog) => tracing::info!(
            event = "database_catalog",
            phase = "end",
            outcome = "success",
            elapsed_ms = elapsed_ms(started),
            count = catalog.databases.len(),
            has_more = catalog.has_more
        ),
        Err(error) => tracing::error!(
            event = "database_catalog",
            phase = "end",
            outcome = "failure",
            elapsed_ms = elapsed_ms(started),
            error_kind = explorer_error_kind(error)
        ),
    }
}

fn log_table_catalog_result(result: &Result<TableCatalogRecord, ExplorerError>, started: Instant) {
    match result {
        Ok(catalog) => tracing::info!(
            event = "table_catalog",
            phase = "end",
            outcome = "success",
            elapsed_ms = elapsed_ms(started),
            count = catalog.tables.len(),
            has_more = catalog.has_more
        ),
        Err(error) => tracing::error!(
            event = "table_catalog",
            phase = "end",
            outcome = "failure",
            elapsed_ms = elapsed_ms(started),
            error_kind = explorer_error_kind(error)
        ),
    }
}

fn log_table_page_result(result: &Result<TablePageRecord, ExplorerError>, started: Instant) {
    match result {
        Ok(page) => tracing::info!(
            event = "table_page",
            phase = "end",
            outcome = "success",
            elapsed_ms = elapsed_ms(started),
            connection_ms = page.connection_acquire_ms,
            metadata_ms = page.metadata_ms,
            query_ms = page.query_decode_ms,
            pool_reused = page.pool_reused,
            rows = page.row_count,
            columns = page.column_count
        ),
        Err(error) => tracing::error!(
            event = "table_page",
            phase = "end",
            outcome = "failure",
            elapsed_ms = elapsed_ms(started),
            error_kind = explorer_error_kind(error)
        ),
    }
}

fn log_connection_test_result(
    result: &Result<(), ExplorerError>,
    started: Instant,
    source: &'static str,
) {
    match result {
        Ok(()) => tracing::info!(
            event = "connection_test",
            phase = "end",
            outcome = "success",
            source,
            elapsed_ms = elapsed_ms(started)
        ),
        Err(error) => tracing::error!(
            event = "connection_test",
            phase = "end",
            outcome = "failure",
            source,
            elapsed_ms = elapsed_ms(started),
            error_kind = explorer_error_kind(error)
        ),
    }
}

const fn explorer_error_kind(error: &ExplorerError) -> &'static str {
    match error {
        ExplorerError::InvalidProfile => "invalid_profile",
        ExplorerError::ProfileNotFound => "profile_not_found",
        ExplorerError::Persistence => "persistence",
        ExplorerError::Connection => "connection",
        ExplorerError::Explorer => "explorer",
        ExplorerError::OperationTimedOut => "timeout",
        ExplorerError::Initialization => "initialization",
        ExplorerError::ReadOnly => "read_only",
        ExplorerError::InvalidCellUpdate => "invalid_cell_update",
        ExplorerError::InvalidRowDelete => "invalid_row_delete",
        ExplorerError::InvalidQuery => "invalid_query",
        ExplorerError::QueryDecode => "query_decode",
        ExplorerError::RowCountMismatch => "row_count_mismatch",
        ExplorerError::InvalidConnectionTimeout => "invalid_connection_timeout",
    }
}

fn access_mode_from_ffi(value: ProfileAccessMode) -> AccessMode {
    match value {
        ProfileAccessMode::ReadOnly => AccessMode::ReadOnly,
        ProfileAccessMode::ReadWrite => AccessMode::ReadWrite,
    }
}
fn access_mode_to_ffi(value: AccessMode) -> ProfileAccessMode {
    match value {
        AccessMode::ReadOnly => ProfileAccessMode::ReadOnly,
        AccessMode::ReadWrite => ProfileAccessMode::ReadWrite,
    }
}
fn tls_mode_from_ffi(value: ProfileTlsMode) -> TlsMode {
    match value {
        ProfileTlsMode::Disabled => TlsMode::Disabled,
        ProfileTlsMode::Preferred => TlsMode::Preferred,
        ProfileTlsMode::Required => TlsMode::Required,
    }
}
fn tls_mode_to_ffi(value: TlsMode) -> ProfileTlsMode {
    match value {
        TlsMode::Disabled => ProfileTlsMode::Disabled,
        TlsMode::Preferred => ProfileTlsMode::Preferred,
        TlsMode::Required => ProfileTlsMode::Required,
    }
}

fn diagnostics_outcome_to_ffi(value: ConnectorDiagnosticOutcome) -> DiagnosticsEventOutcome {
    match value {
        ConnectorDiagnosticOutcome::Success => DiagnosticsEventOutcome::Success,
        ConnectorDiagnosticOutcome::Error => DiagnosticsEventOutcome::Error,
        ConnectorDiagnosticOutcome::Timeout => DiagnosticsEventOutcome::Timeout,
    }
}

fn diagnostics_cache_state_to_ffi(
    value: ConnectorDiagnosticCacheState,
) -> DiagnosticsEventCacheState {
    match value {
        ConnectorDiagnosticCacheState::Hit => DiagnosticsEventCacheState::Hit,
        ConnectorDiagnosticCacheState::Miss => DiagnosticsEventCacheState::Miss,
        ConnectorDiagnosticCacheState::Eviction => DiagnosticsEventCacheState::Eviction,
    }
}

fn diagnostics_event_record(event: ConnectorDiagnosticEvent) -> DiagnosticsEventRecord {
    DiagnosticsEventRecord {
        sequence: event.sequence,
        timestamp_ms: event.timestamp_ms,
        operation: event.operation,
        database: event.database,
        table: event.table,
        sql: event.sql,
        parameter_count: event.parameter_count,
        parameters: event.parameters,
        outcome: diagnostics_outcome_to_ffi(event.outcome),
        duration_us: event.duration_us,
        rows: event.rows,
        columns: event.columns,
        bytes: event.bytes,
        error_kind: event.error_kind,
        cache_state: event.cache_state.map(diagnostics_cache_state_to_ffi),
        explorer_reused: event.explorer_reused,
    }
}

fn diagnostics_stats_record(stats: ConnectorDiagnosticStats) -> DiagnosticsStatsRecord {
    DiagnosticsStatsRecord {
        enabled: stats.enabled,
        event_count: stats.event_count,
        retained_bytes: stats.retained_bytes,
        recorded_events: stats.recorded_events,
        evicted_events: stats.evicted_events,
        oversize_dropped_events: stats.oversize_dropped_events,
        contention_dropped_events: stats.contention_dropped_events,
        dropped_events: stats.dropped_events,
        statement_count: stats.statement_count,
        success_count: stats.success_count,
        error_count: stats.error_count,
        timeout_count: stats.timeout_count,
        total_duration_us: stats.total_duration_us,
        minimum_duration_us: stats.minimum_duration_us,
        maximum_duration_us: stats.maximum_duration_us,
        average_duration_us: stats.average_duration_us,
        p50_duration_us: stats.p50_duration_us,
        p95_duration_us: stats.p95_duration_us,
        rows_returned: stats.rows_returned,
        columns_returned: stats.columns_returned,
        bytes_returned: stats.bytes_returned,
        cache_hits: stats.cache_hits,
        cache_misses: stats.cache_misses,
        cache_evictions: stats.cache_evictions,
        explorer_reused_count: stats.explorer_reused_count,
        explorer_new_count: stats.explorer_new_count,
        operation_counts: stats
            .operation_counts
            .into_iter()
            .map(|item| DiagnosticsOperationCountRecord {
                operation: item.operation,
                count: item.count,
            })
            .collect(),
    }
}

fn diagnostics_snapshot_record(snapshot: ConnectorDiagnosticSnapshot) -> DiagnosticsSnapshotRecord {
    DiagnosticsSnapshotRecord {
        events: snapshot
            .events
            .into_iter()
            .map(diagnostics_event_record)
            .collect(),
        stats: diagnostics_stats_record(snapshot.stats),
    }
}

fn engine_health_for_version(version: &str) -> Result<EngineHealth, EngineHealthError> {
    if version.is_empty() {
        return Err(EngineHealthError::VersionUnavailable);
    }

    Ok(EngineHealth {
        status: EngineStatus::Ready,
        version: version.to_owned(),
    })
}

/// Reports the internal components linked into the boundary crate.
///
/// This is a build-time skeleton check, not part of the exported Swift API.
#[doc(hidden)]
#[must_use]
pub const fn linked_components() -> [&'static str; 4] {
    [
        my_dbms_domain::COMPONENT_NAME,
        my_dbms_connectors::COMPONENT_NAME,
        my_dbms_persistence::COMPONENT_NAME,
        my_dbms_policy::COMPONENT_NAME,
    ]
}

uniffi::setup_scaffolding!();

#[cfg(test)]
mod tests {
    use super::{
        browse_page_size_value, browse_request, cell_read_request, cell_update_request,
        column_chunks, column_record, diagnostics_snapshot_record, engine_health_for_version,
        estimate_continuation_bytes, estimate_extra_sorts_bytes, estimate_table_session_bytes,
        explorer_error_kind, filter_database_catalog, filter_summary_json, offset_bucket,
        page_for_known_schema, plan_failed_statement_metadata_invalidation,
        plan_write_invalidation, profile_from_input, profile_record, sanitize_usage_event,
        table_filter_operator, table_overview_record, table_page_record, table_schema_generation,
        table_sort_from_input, test_draft_connection, truncate_to, usage_transition_kinds,
        validate_app_setting, validate_database_name, validate_profile_id, validate_session_id,
        BrowsePageSize, BufferedUsageEvent, CachedDatabaseCatalog, CachedTableCatalog,
        CellReadInput, CellUpdateInput, ColumnChunk, ColumnDescription, ColumnKind,
        CompletionCacheEntry, CompletionMemo, ConnectionProfileInput, ConnectorError,
        ContinuationFetchOutcome, ContinuationStartOutcome, EngineHealth, EngineHealthError,
        EngineStatus, ExplorerEngine, ExplorerError, ForeignKeyDescription, MysqlCancelOutcome,
        PoolMemo, PrimaryKeyValueInput, ProfileAccessMode, ProfileEngine, ProfileTarget,
        ProfileTlsMode, QueryContinuationGuard, QueryInput, RecentQuickConnectRecord,
        RecentVisitedTableRecord, RowDeleteInput, RowDeleteRowInput, SqlCompletionKind,
        SqlCompletionRecord, TableBrowseInput, TableBrowsePreferenceRecord, TableColumnRecord,
        TableExportInput, TableFilterInput, TableFilterOperator, TablePageRecord,
        TableSessionCache, TableSessionKey, TableSortDirection, TableSortInput, UsageEventKind,
        WriteInvalidation, MAX_APP_SETTING_KEY_BYTES, MAX_APP_SETTING_VALUE_BYTES,
        MAX_USAGE_BUFFER_EVENTS, MAX_USAGE_FLUSH_ATTEMPTS, SCHEMA_MEMO_MAX_ENTRIES,
        TABLE_CATALOG_MEMO_MAX_ENTRIES, TABLE_SESSION_CACHE_MAX_BYTES,
    };
    use my_dbms_persistence::{CachedTableSchema, ConnectionProfileId, UsageEvent};
    use std::sync::{atomic::Ordering, Arc};

    use my_dbms_connectors::diagnostics::{
        DiagnosticDetails, DiagnosticOutcome, DiagnosticsRecorder,
    };

    /// PERF-1 measurement harness; run with
    /// `cargo test -p my-dbms-ffi --release perf1_boundary -- --ignored --nocapture`.
    #[test]
    #[ignore = "timing harness, prints numbers"]
    fn perf1_boundary_cost_500x30() {
        use my_dbms_connectors::TableCellValue as V;
        use std::time::Instant;
        use uniffi::{Lift, Lower};
        let build_rows = |wide_text: bool| -> Vec<Vec<V>> {
            (0..500_i64)
                .map(|r| {
                    (0..30_i64)
                        .map(|c| match c % 6 {
                            0 => V::SignedInteger(r * 31 + c),
                            1 => V::Text {
                                value: if wide_text {
                                    "x".repeat(400)
                                } else {
                                    format!("value-{r}-{c}")
                                },
                                truncated: false,
                            },
                            2 => V::DateTime("2026-09-29 10:11:12".to_string()),
                            3 => V::FloatingPoint(f64::from(i32::try_from(r).unwrap_or(0)) * 0.5),
                            4 => V::Null,
                            _ => V::Decimal(format!("{r}.{c:02}")),
                        })
                        .collect()
                })
                .collect()
        };
        for wide in [false, true] {
            let started = Instant::now();
            let chunks = column_chunks(build_rows(wide));
            let build = started.elapsed();
            let record = TablePageRecord {
                columns: None,
                column_chunks: chunks,
                offset: 0,
                page_size: 500,
                has_more: true,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: true,
                row_count: 500,
                column_count: 30,
                schema_generation: 1,
                effective_sort: None,
            };
            let shared = Arc::new(record);
            let started = Instant::now();
            let cloned = super::shared_page_for_known_schema(Arc::clone(&shared), Some(1));
            let clone = started.elapsed();
            let started = Instant::now();
            let buffer = <TablePageRecord as Lower<crate::UniFfiTag>>::lower(cloned);
            let lower = started.elapsed();
            let bytes = buffer.len();
            let started = Instant::now();
            let lifted =
                <TablePageRecord as Lift<crate::UniFfiTag>>::try_lift(buffer).expect("lift");
            let lift = started.elapsed();
            assert_eq!(lifted.row_count, 500);
            println!(
                "perf1 wide_text={wide} build_chunks={build:?} clone={clone:?} lower={lower:?} lift(rust-side proxy for swift decode)={lift:?} bytes={bytes}"
            );
        }
    }

    #[test]
    fn health_is_one_typed_bounded_record() {
        assert_eq!(
            engine_health_for_version("1.2.3").expect("fixture version should be accepted"),
            EngineHealth {
                status: EngineStatus::Ready,
                version: "1.2.3".to_owned(),
            }
        );
    }

    #[test]
    fn connection_failures_map_to_connection_error_and_retry_browse() {
        assert!(matches!(
            super::map_connector_error(&ConnectorError::ConnectionFailed {
                operation: "fetch table page"
            }),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_connector_error(&ConnectorError::DatabaseOperation {
                operation: "fetch table page"
            }),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_query_error(&ConnectorError::ConnectionFailed {
                operation: "run query"
            }),
            ExplorerError::Connection
        ));
        assert!(super::is_retryable_browse_error(
            &ConnectorError::ConnectionFailed {
                operation: "acquire connection"
            }
        ));
        assert!(super::is_retryable_browse_error(
            &ConnectorError::DatabaseOperation {
                operation: "fetch table page"
            }
        ));
        assert!(!super::is_retryable_browse_error(
            &ConnectorError::OperationTimedOut {
                operation: "fetch table page"
            }
        ));
        assert!(!super::is_retryable_browse_error(
            &ConnectorError::InvalidBrowseRequest
        ));
    }

    #[test]
    fn pooled_acquire_timeout_never_triggers_a_fresh_state_retry() {
        // A saturated pool maps to OperationTimedOut in the connector; the
        // engine must keep its healthy cached pool instead of rebuilding it.
        assert!(!super::is_retryable_browse_error(
            &ConnectorError::OperationTimedOut {
                operation: "acquire connection"
            }
        ));
        assert!(matches!(
            super::map_connector_error(&ConnectorError::OperationTimedOut {
                operation: "acquire connection"
            }),
            ExplorerError::OperationTimedOut
        ));
    }

    #[test]
    fn write_invalidation_drops_only_the_written_database_scope() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let columns = fixture_columns();
        engine
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns, None, &[])
            .expect("cache write should succeed");
        engine
            .write_cached_schema(&profile.id, "tenant_b", "orders", &columns, None, &[])
            .expect("cache write should succeed");
        let key_a = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let key_b = (
            profile.id.clone(),
            "tenant_b".to_owned(),
            "orders".to_owned(),
        );
        // Populate the in-process memo for both databases.
        assert!(engine
            .cached_columns(&key_a, &profile.id, "tenant_a", "orders")
            .expect("read should succeed")
            .is_some());
        assert!(engine
            .cached_columns(&key_b, &profile.id, "tenant_b", "orders")
            .expect("read should succeed")
            .is_some());

        engine
            .invalidate_database_scope(&profile.id, "tenant_a")
            .expect("invalidation should succeed");

        assert!(engine
            .read_cached_columns(&profile.id, "tenant_a", "orders")
            .expect("read should succeed")
            .is_none());
        assert!(engine
            .read_cached_columns(&profile.id, "tenant_b", "orders")
            .expect("read should succeed")
            .is_some());
        assert!(!engine
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&key_a));
        assert!(engine
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&key_b));
    }

    #[test]
    fn diagnostics_ffi_mapping_preserves_optional_bytes_and_drop_causes() {
        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        let span = recorder
            .begin_statement("run query", None, None, "SELECT 1", 0)
            .expect("diagnostics should be enabled");
        recorder.finish(
            span,
            DiagnosticOutcome::Success,
            None,
            DiagnosticDetails::default(),
        );

        let record = diagnostics_snapshot_record(recorder.snapshot(10));
        assert_eq!(record.stats.recorded_events, 1);
        assert_eq!(record.stats.event_count, 1);
        assert_eq!(record.stats.bytes_returned, None);
        assert_eq!(record.stats.evicted_events, 0);
        assert_eq!(record.stats.oversize_dropped_events, 0);
        assert_eq!(record.stats.contention_dropped_events, 0);
        assert_eq!(record.stats.dropped_events, 0);
        assert_eq!(record.events[0].explorer_reused, None);
    }

    #[test]
    fn diagnostics_engine_lifecycle_enables_clears_and_disables_capture() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("engine should open");

        let initially_disabled = engine.diagnostics_snapshot(10);
        assert!(!initially_disabled.stats.enabled);
        assert!(initially_disabled.events.is_empty());

        engine.diagnostics_set_enabled(true);
        engine.diagnostics.record_signal(
            "lifecycle_signal",
            Some("tenant"),
            Some("events"),
            DiagnosticOutcome::Success,
            DiagnosticDetails::default(),
        );
        let captured = engine.diagnostics_snapshot(10);
        assert!(captured.stats.enabled);
        assert_eq!(captured.stats.recorded_events, 1);
        assert_eq!(captured.events.len(), 1);
        assert_eq!(captured.events[0].operation, "lifecycle_signal");

        engine.diagnostics_clear();
        let cleared = engine.diagnostics_snapshot(10);
        assert!(cleared.stats.enabled, "clear preserves enabled state");
        assert!(cleared.events.is_empty());
        assert_eq!(cleared.stats.recorded_events, 0);

        engine.diagnostics_set_enabled(false);
        engine.diagnostics.record_signal(
            "ignored_signal",
            None,
            None,
            DiagnosticOutcome::Success,
            DiagnosticDetails::default(),
        );
        let disabled = engine.diagnostics_snapshot(10);
        assert!(!disabled.stats.enabled);
        assert!(disabled.events.is_empty());
        assert_eq!(disabled.stats.recorded_events, 0);
    }

    fn catalog(names: &[&str]) -> CachedDatabaseCatalog {
        CachedDatabaseCatalog {
            databases: names.iter().map(|name| (*name).to_owned()).collect(),
            has_more: false,
        }
    }

    #[test]
    fn catalog_filter_supports_ordered_token_queries() {
        let cached = catalog(&["north_multitenant", "background_workflow", "system"]);
        assert_eq!(
            filter_database_catalog(&cached, Some("nor mul")).databases,
            vec!["north_multitenant"]
        );
        assert_eq!(
            filter_database_catalog(&cached, Some("BACK\twork")).databases,
            vec!["background_workflow"]
        );
        assert_eq!(
            filter_database_catalog(&cached, Some("mul nor")).databases,
            Vec::<String>::new(),
            "reversed tokens must not match"
        );
    }

    #[test]
    fn catalog_filter_ranks_starting_matches_first() {
        let cached = catalog(&[
            "tenant_north_multitenant",
            "north_multitenant",
            "multitenant_prod",
        ]);
        assert_eq!(
            filter_database_catalog(&cached, Some("multi")).databases,
            vec![
                "multitenant_prod",
                "north_multitenant",
                "tenant_north_multitenant"
            ],
            "prefix matches first, then earliest first-token hit"
        );
    }

    #[test]
    fn catalog_filter_preserves_order_for_empty_and_unranked_matches() {
        let cached = catalog(&["tenant_b", "tenant_a"]);
        assert_eq!(
            filter_database_catalog(&cached, None).databases,
            vec!["tenant_b", "tenant_a"]
        );
        assert_eq!(
            filter_database_catalog(&cached, Some("   ")).databases,
            vec!["tenant_b", "tenant_a"]
        );
        assert_eq!(
            filter_database_catalog(&cached, Some("tenant")).databases,
            vec!["tenant_b", "tenant_a"],
            "equal ranks keep catalog order"
        );
    }

    #[test]
    fn table_overview_conversion_preserves_indexes_and_statistics() {
        let overview = my_dbms_connectors::TableOverview {
            columns: vec![ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            }],
            indexes: vec![
                my_dbms_connectors::TableIndexDescription {
                    name: "PRIMARY".to_owned(),
                    columns: vec!["id".to_owned()],
                    is_unique: true,
                    is_primary: true,
                    index_type: "BTREE".to_owned(),
                    cardinality: Some(12),
                },
                my_dbms_connectors::TableIndexDescription {
                    name: "idx_unanalyzed".to_owned(),
                    columns: vec!["name".to_owned()],
                    is_unique: false,
                    is_primary: false,
                    index_type: "BTREE".to_owned(),
                    cardinality: None,
                },
            ],
            stats: my_dbms_connectors::TableStats {
                engine: Some("InnoDB".to_owned()),
                collation: Some("utf8mb4_0900_ai_ci".to_owned()),
                comment: None,
                estimated_rows: Some(12),
                data_length: Some(4_096),
                index_length: Some(1_024),
                created_at: None,
                updated_at: None,
                data_free: Some(0),
                avg_row_length: Some(128),
                row_format: Some("Dynamic".to_owned()),
                auto_increment_next: Some(13),
                charset: Some("utf8mb4".to_owned()),
            },
        };

        let record = table_overview_record(overview);

        assert!(record.columns[0].is_auto_increment);
        assert_eq!(record.indexes[0].columns, ["id"]);
        assert_eq!(record.indexes[0].cardinality, Some(12));
        assert_eq!(record.indexes[1].cardinality, None);
        assert_eq!(record.stats.engine.as_deref(), Some("InnoDB"));
        assert_eq!(record.stats.estimated_rows, Some(12));
        assert_eq!(record.stats.data_free, Some(0));
        assert_eq!(record.stats.avg_row_length, Some(128));
        assert_eq!(record.stats.row_format.as_deref(), Some("Dynamic"));
        assert_eq!(record.stats.charset.as_deref(), Some("utf8mb4"));
        assert_eq!(record.stats.auto_increment_next, Some(13));
    }

    #[test]
    fn schema_generation_is_stable_and_columns_are_omitted_only_on_match() {
        let columns = vec![ColumnDescription {
            name: "id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: true,
        }];
        let generation = table_schema_generation(&columns);
        assert_eq!(generation, table_schema_generation(&columns));

        let mut changed = columns.clone();
        changed[0].data_type = "varchar(32)".to_owned();
        assert_ne!(generation, table_schema_generation(&changed));

        let page = TablePageRecord {
            columns: Some(Vec::new()),
            column_chunks: Vec::new(),
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count: 0,
            column_count: 0,
            schema_generation: generation,
            effective_sort: None,
        };
        assert!(page_for_known_schema(page.clone(), Some(generation))
            .columns
            .is_none());
        assert!(
            page_for_known_schema(page, Some(generation.wrapping_add(1)))
                .columns
                .is_some()
        );
    }

    #[test]
    fn empty_version_maps_to_explicit_error() {
        assert!(matches!(
            engine_health_for_version(""),
            Err(EngineHealthError::VersionUnavailable)
        ));
    }

    #[test]
    fn telemetry_error_categories_are_fixed_and_redacted() {
        let categories = [
            explorer_error_kind(&ExplorerError::InvalidProfile),
            explorer_error_kind(&ExplorerError::ProfileNotFound),
            explorer_error_kind(&ExplorerError::Persistence),
            explorer_error_kind(&ExplorerError::Connection),
            explorer_error_kind(&ExplorerError::Explorer),
            explorer_error_kind(&ExplorerError::OperationTimedOut),
            explorer_error_kind(&ExplorerError::Initialization),
        ];
        assert_eq!(
            categories,
            [
                "invalid_profile",
                "profile_not_found",
                "persistence",
                "connection",
                "explorer",
                "timeout",
                "initialization",
            ]
        );
        assert!(categories.iter().all(|category| {
            !category.contains("password")
                && !category.contains("host")
                && !category.contains("database")
        }));
    }

    #[test]
    fn invalid_row_delete_maps_to_stable_telemetry_category() {
        assert_eq!(
            explorer_error_kind(&ExplorerError::InvalidRowDelete),
            "invalid_row_delete"
        );
    }

    fn input(password: &str) -> ConnectionProfileInput {
        ConnectionProfileInput {
            id: "profile-a".to_owned(),
            name: "Demo".to_owned(),
            host: "db.example.test".to_owned(),
            port: 3306,
            username: "reader".to_owned(),
            password: password.to_owned(),
            replace_saved_password: true,
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    #[test]
    fn profile_input_validation_retains_explicit_access_and_redacts_password() {
        let password = "must-never-appear-in-debug";
        let mut write_input = input(password);
        write_input.access_mode = ProfileAccessMode::ReadWrite;
        write_input.folder = Some("Stage".to_owned());
        let profile = profile_from_input(&write_input).expect("valid profile");
        assert_eq!(profile.access_mode(), my_dbms_domain::AccessMode::ReadWrite);
        assert_eq!(profile.folder(), Some("Stage"));
        assert!(!format!("{write_input:?}").contains(password));
    }

    #[test]
    fn profile_input_accepts_tunnel_with_no_username_or_password() {
        let mut tunnel_input = input("");
        tunnel_input.username.clear();

        let profile =
            profile_from_input(&tunnel_input).expect("host and port should be sufficient");

        assert!(profile.username().is_empty());
    }

    fn d1_input(database: Option<&str>) -> ConnectionProfileInput {
        ConnectionProfileInput {
            id: "d1-shop1".to_owned(),
            name: "shop1 prod".to_owned(),
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
            replace_saved_password: true,
            access_mode: ProfileAccessMode::ReadWrite,
            tls_mode: ProfileTlsMode::Disabled,
            default_database: database.map(str::to_owned),
            folder: None,
            engine: ProfileEngine::D1,
            d1_account_id: Some("  acct-123  ".to_owned()),
        }
    }

    #[test]
    fn d1_profile_input_requires_database_name() {
        assert!(matches!(
            profile_from_input(&d1_input(None)),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            profile_from_input(&d1_input(Some(""))),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn d1_profile_input_preserves_access_mode_and_trims_account_id() {
        let profile = profile_from_input(&d1_input(Some("shop1-prod"))).expect("valid D1 profile");

        assert_eq!(profile.engine(), my_dbms_domain::ConnectionEngine::D1);
        assert_eq!(profile.access_mode(), my_dbms_domain::AccessMode::ReadWrite);
        assert_eq!(profile.default_database(), Some("shop1-prod"));
        assert_eq!(profile.d1_account_id(), Some("acct-123"));
        let record = profile_record(&profile);
        assert_eq!(record.engine, ProfileEngine::D1);
        assert_eq!(record.d1_account_id.as_deref(), Some("acct-123"));
    }

    #[test]
    fn d1_profile_target_uses_database_and_account_instead_of_transport_fields() {
        let profile = profile_from_input(&d1_input(Some("shop1-prod"))).expect("valid D1 profile");

        let target = ProfileTarget::resolve(&profile, String::new(), None, None)
            .expect("D1 profile resolves");

        match target {
            ProfileTarget::D1 {
                database,
                account_id,
                access_mode,
            } => {
                assert_eq!(database, "shop1-prod");
                assert_eq!(account_id.as_deref(), Some("acct-123"));
                // The form's choice is honored instead of being forced to
                // read-only, because D1 edits run through the wrangler CLI on
                // the user's own login.
                assert_eq!(access_mode, my_dbms_domain::AccessMode::ReadWrite);
            }
            ProfileTarget::MySql(_) => panic!("a D1 profile must never resolve to a MySQL target"),
        }
    }

    #[test]
    fn d1_guarded_update_reports_unsupported_without_writing() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(d1_input(Some("shop1-prod")))
            .expect("d1 profile saves");
        let database = "shop1-prod";

        // Prime memo/durable metadata so no wrangler call is needed: reaching
        // the D1 write branch at all would otherwise fail here.
        engine
            .write_cached_schema(
                &profile.id,
                database,
                "orders",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("schema cache write");
        let version = engine
            .current_data_version()
            .expect("data version should read");
        engine
            .schema_memo
            .lock()
            .expect("memo lock")
            .insert_primary_keys(
                &(profile.id.clone(), database.to_owned(), "orders".to_owned()),
                Arc::new(vec!["id".to_owned()]),
                version,
            );

        let outcome = engine
            .update_cell_guarded(
                "tab-a".to_owned(),
                profile.id.clone(),
                database.to_owned(),
                "orders".to_owned(),
                CellUpdateInput {
                    target_column: "status".to_owned(),
                    primary_key_values: vec![PrimaryKeyValueInput {
                        column: "id".to_owned(),
                        value: "1".to_owned(),
                    }],
                    new_value: Some("paid".to_owned()),
                },
                Some("new".to_owned()),
                false,
            )
            .expect("D1 must return an outcome, not a wrangler error");
        assert_eq!(outcome, super::GuardedCellWriteOutcome::GuardUnsupported);
    }

    #[test]
    fn d1_read_only_profile_rejects_writes_before_running_wrangler() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mut input = d1_input(Some("shop1-prod"));
        input.access_mode = ProfileAccessMode::ReadOnly;
        let profile = engine
            .save_profile(input)
            .expect("D1 profile saves without contacting Cloudflare");
        assert_eq!(profile.engine, ProfileEngine::D1);

        let error = engine
            .update_cell(
                "tab-a".to_owned(),
                profile.id,
                "shop1-prod".to_owned(),
                "orders".to_owned(),
                CellUpdateInput {
                    target_column: "status".to_owned(),
                    primary_key_values: vec![PrimaryKeyValueInput {
                        column: "id".to_owned(),
                        value: "1".to_owned(),
                    }],
                    new_value: None,
                },
            )
            .expect_err("D1 profile must reject writes");
        assert!(matches!(error, ExplorerError::ReadOnly));
    }

    #[test]
    fn read_only_profile_rejects_cell_update_with_stable_error_before_connecting() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let error = engine
            .update_cell(
                "tab-a".to_owned(),
                profile.id,
                "tenant_a".to_owned(),
                "orders".to_owned(),
                CellUpdateInput {
                    target_column: "status".to_owned(),
                    primary_key_values: vec![PrimaryKeyValueInput {
                        column: "id".to_owned(),
                        value: "1".to_owned(),
                    }],
                    new_value: None,
                },
            )
            .expect_err("read-only profile must reject the command");
        assert!(matches!(error, ExplorerError::ReadOnly));
    }

    #[test]
    fn read_only_profile_rejects_guarded_cell_update_before_connecting() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let error = engine
            .update_cell_guarded(
                "tab-a".to_owned(),
                profile.id,
                "tenant_a".to_owned(),
                "orders".to_owned(),
                CellUpdateInput {
                    target_column: "status".to_owned(),
                    primary_key_values: vec![PrimaryKeyValueInput {
                        column: "id".to_owned(),
                        value: "1".to_owned(),
                    }],
                    new_value: Some("shipped".to_owned()),
                },
                Some("pending".to_owned()),
                false,
            )
            .expect_err("read-only profile must reject the guarded write");
        assert!(matches!(error, ExplorerError::ReadOnly));
    }

    #[test]
    fn read_only_profile_rejects_row_delete_with_stable_error_before_connecting() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let error = engine
            .delete_rows(
                "tab-a".to_owned(),
                profile.id,
                "tenant_a".to_owned(),
                "orders".to_owned(),
                RowDeleteInput {
                    rows: vec![RowDeleteRowInput {
                        primary_key_values: vec![PrimaryKeyValueInput {
                            column: "id".to_owned(),
                            value: "1".to_owned(),
                        }],
                    }],
                },
            )
            .expect_err("read-only profile must reject the command");
        assert!(matches!(error, ExplorerError::ReadOnly));
    }

    #[test]
    fn pool_memo_serves_only_current_epoch_entries() {
        let mut memo = PoolMemo::default();
        assert!(memo.is_empty());

        memo.publish("p1".to_owned(), "pool-v1", 0, 0);
        assert_eq!(memo.get("p1", 0), Some("pool-v1"));
        assert_eq!(memo.len(), 1);

        // A profile mutation invalidates the entry: the stale pool is evicted
        // on read instead of served, and a failed reconnect leaves no dead
        // pool behind.
        assert_eq!(memo.get("p1", 1), None);
        assert!(memo.is_empty());
    }

    #[test]
    fn pool_memo_never_publishes_a_pool_built_before_a_profile_mutation() {
        let mut memo = PoolMemo::default();

        // Simulates the resurrection race: a connect() started at epoch 0,
        // a save/delete bumped the epoch to 1, then the handshake finished
        // and tried to publish. The obsolete pool must not be cached — and
        // any stale entry already present must be dropped.
        memo.publish("p1".to_owned(), "pool-stale", 0, 0);
        memo.publish("p1".to_owned(), "pool-late", 0, 1);
        assert!(memo.is_empty());
        assert_eq!(memo.get("p1", 1), None);

        // A pool built and published within one epoch caches normally and is
        // replaced by a newer build for the same epoch.
        memo.publish("p1".to_owned(), "pool-current", 1, 1);
        assert_eq!(memo.get("p1", 1), Some("pool-current"));
        memo.publish("p1".to_owned(), "pool-rebuilt", 1, 1);
        assert_eq!(memo.get("p1", 1), Some("pool-rebuilt"));

        // Invalidation drops only the targeted profile's entry.
        memo.publish("p2".to_owned(), "pool-p2", 1, 1);
        memo.remove("p1");
        assert_eq!(memo.len(), 1);
        assert_eq!(memo.get("p2", 1), Some("pool-p2"));
    }

    #[test]
    fn saving_and_deleting_a_profile_bumps_the_pool_epoch() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        assert_eq!(engine.pool_epoch.load(Ordering::Acquire), 0);

        let profile = engine.save_profile(input("")).expect("profile saves");
        let after_save = engine.pool_epoch.load(Ordering::Acquire);
        assert_eq!(after_save, 1);

        engine
            .save_profile(input(""))
            .expect("second save also bumps the epoch");
        assert_eq!(engine.pool_epoch.load(Ordering::Acquire), 2);

        engine.delete_profile(profile.id).expect("delete succeeds");
        assert_eq!(engine.pool_epoch.load(Ordering::Acquire), 3);
    }

    #[test]
    fn recent_database_ffi_is_bounded_ordered_and_profile_scoped() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let first = engine.save_profile(input("")).expect("first profile saves");
        let mut second_input = input("");
        second_input.id = "profile-b".to_owned();
        let second = engine
            .save_profile(second_input)
            .expect("second profile saves");

        for database in ["one", "two", "three", "four", "five", "six"] {
            engine
                .record_recent_database(first.id.clone(), database.to_owned())
                .expect("recent database records");
        }
        engine
            .record_recent_database(first.id.clone(), "three".to_owned())
            .expect("duplicate promotes");
        engine
            .record_recent_database(second.id.clone(), "other".to_owned())
            .expect("second profile records");

        assert_eq!(
            engine
                .recent_databases(first.id.clone())
                .expect("first list"),
            ["three", "six", "five", "four", "two"]
        );
        assert_eq!(
            engine.recent_databases(second.id).expect("second list"),
            ["other"]
        );
        assert!(engine
            .record_recent_database(first.id, " invalid ".to_owned())
            .is_err());
    }

    #[test]
    fn recent_quick_connect_ffi_is_global_bounded_and_durable() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("engine state should open");
        let first = engine.save_profile(input("")).expect("first profile saves");
        let mut second_input = input("");
        second_input.id = "profile-b".to_owned();
        let second = engine
            .save_profile(second_input)
            .expect("second profile saves");

        for index in 0..11 {
            engine
                .record_recent_quick_connect(
                    first.id.clone(),
                    format!("database_{index}"),
                    format!("table_{index}"),
                )
                .expect("quick-connect records");
        }
        engine
            .record_recent_quick_connect(
                first.id.clone(),
                "database_2".to_owned(),
                "invoices".to_owned(),
            )
            .expect("duplicate promotes and updates table");
        engine
            .record_recent_quick_connect(
                second.id.clone(),
                "database_b".to_owned(),
                "orders".to_owned(),
            )
            .expect("second profile records");

        let destinations = engine
            .recent_quick_connects()
            .expect("quick-connect list succeeds");
        assert_eq!(destinations.len(), 10);
        assert_eq!(
            destinations[0],
            RecentQuickConnectRecord {
                profile_id: second.id.clone(),
                database_name: "database_b".to_owned(),
                table_name: "orders".to_owned(),
            }
        );
        assert_eq!(
            destinations
                .iter()
                .filter(|destination| destination.database_name == "database_2")
                .count(),
            1
        );
        assert_eq!(
            destinations
                .iter()
                .find(|destination| destination.database_name == "database_2")
                .expect("promoted destination remains")
                .table_name,
            "invoices"
        );

        let reopened = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("reopened engine should open");
        assert_eq!(
            reopened.recent_quick_connects().expect("reopened list"),
            destinations
        );
        assert!(reopened
            .delete_profile(second.id)
            .expect("second profile deletes"));
        assert!(reopened
            .recent_quick_connects()
            .expect("list after profile deletion")
            .iter()
            .all(|destination| destination.profile_id == first.id));
        assert!(reopened
            .record_recent_quick_connect(first.id, " invalid ".to_owned(), "orders".to_owned(),)
            .is_err());
    }

    #[test]
    fn recent_visited_table_ffi_is_global_bounded_and_durable() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("engine state should open");
        let first = engine.save_profile(input("")).expect("first profile saves");
        let mut second_input = input("");
        second_input.id = "profile-b".to_owned();
        let second = engine
            .save_profile(second_input)
            .expect("second profile saves");

        for index in 0..51 {
            engine
                .record_recent_visited_table(
                    first.id.clone(),
                    "tenant".to_owned(),
                    format!("table_{index:02}"),
                )
                .expect("visited table records");
        }
        engine
            .record_recent_visited_table(
                first.id.clone(),
                "tenant".to_owned(),
                "table_02".to_owned(),
            )
            .expect("duplicate promotes");
        engine
            .record_recent_visited_table(
                second.id.clone(),
                "tenant".to_owned(),
                "orders".to_owned(),
            )
            .expect("second profile records");

        let destinations = engine
            .recent_visited_tables()
            .expect("visited-table list succeeds");
        assert_eq!(destinations.len(), 50);
        assert_eq!(
            destinations[0],
            RecentVisitedTableRecord {
                profile_id: second.id.clone(),
                database_name: "tenant".to_owned(),
                table_name: "orders".to_owned(),
            }
        );
        assert_eq!(destinations[1].table_name, "table_02");
        assert_eq!(
            destinations
                .iter()
                .filter(|destination| destination.table_name == "table_02")
                .count(),
            1
        );
        assert!(!destinations
            .iter()
            .any(|destination| destination.table_name == "table_00"));

        let reopened = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("reopened engine should open");
        assert_eq!(
            reopened.recent_visited_tables().expect("reopened list"),
            destinations
        );
        assert!(reopened
            .delete_profile(second.id)
            .expect("second profile deletes"));
        assert!(reopened
            .recent_visited_tables()
            .expect("list after profile deletion")
            .iter()
            .all(|destination| destination.profile_id == first.id));
        assert!(reopened
            .record_recent_visited_table(first.id, " invalid ".to_owned(), "orders".to_owned(),)
            .is_err());
        assert!(reopened.recent_visited_tables().is_ok());
    }

    #[test]
    fn table_browse_preference_ffi_round_trips_replaces_and_stays_durable() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        let database = "tenant_a".to_owned();
        let table = "orders".to_owned();

        assert!(engine
            .read_table_browse_preference(profile.id.clone(), database.clone(), table.clone())
            .expect("missing preference reads as none")
            .is_none());

        engine
            .save_table_browse_preference(
                profile.id.clone(),
                database.clone(),
                table.clone(),
                TableBrowsePreferenceRecord {
                    filters: vec![TableFilterInput {
                        column: "status".to_owned(),
                        operator: TableFilterOperator::Equal,
                        value: Some("open".to_owned()),
                        second_value: None,
                    }],
                    sort: Some(TableSortInput {
                        column: "time_created".to_owned(),
                        direction: TableSortDirection::Descending,
                    }),
                },
            )
            .expect("preference saves");

        let loaded = engine
            .read_table_browse_preference(profile.id.clone(), database.clone(), table.clone())
            .expect("saved preference reads back")
            .expect("preference is present");
        assert_eq!(loaded.filters.len(), 1);
        assert_eq!(loaded.filters[0].column, "status");
        assert_eq!(loaded.filters[0].operator, TableFilterOperator::Equal);
        assert_eq!(loaded.filters[0].value.as_deref(), Some("open"));
        let sort = loaded.sort.expect("sort is present");
        assert_eq!(sort.column, "time_created");
        assert_eq!(sort.direction, TableSortDirection::Descending);

        engine
            .save_table_browse_preference(
                profile.id.clone(),
                database.clone(),
                table.clone(),
                TableBrowsePreferenceRecord {
                    filters: Vec::new(),
                    sort: None,
                },
            )
            .expect("cleared preference saves");

        let cleared = engine
            .read_table_browse_preference(profile.id.clone(), database.clone(), table.clone())
            .expect("cleared preference reads back")
            .expect("cleared preference is present");
        assert!(cleared.filters.is_empty());
        assert!(cleared.sort.is_none());

        drop(engine);
        let reopened = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("reopened engine state");
        let durable = reopened
            .read_table_browse_preference(profile.id.clone(), database.clone(), table.clone())
            .expect("durable preference reads back after reopen")
            .expect("preference survives reopen");
        assert!(durable.filters.is_empty());
        assert!(durable.sort.is_none());
    }

    #[test]
    fn table_browse_preference_ffi_is_isolated_per_profile_database_and_table() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let first = engine.save_profile(input("")).expect("first profile saves");
        let mut second_input = input("");
        second_input.id = "profile-b".to_owned();
        let second = engine
            .save_profile(second_input)
            .expect("second profile saves");

        let preference = |column: &str| TableBrowsePreferenceRecord {
            filters: vec![TableFilterInput {
                column: column.to_owned(),
                operator: TableFilterOperator::Contains,
                value: Some("x".to_owned()),
                second_value: None,
            }],
            sort: None,
        };
        engine
            .save_table_browse_preference(
                first.id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
                preference("alpha"),
            )
            .expect("first save");
        engine
            .save_table_browse_preference(
                first.id.clone(),
                "tenant_a".to_owned(),
                "customers".to_owned(),
                preference("beta"),
            )
            .expect("second save");
        engine
            .save_table_browse_preference(
                second.id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
                preference("gamma"),
            )
            .expect("third save");

        let read = |profile_id: String, database: &str, table: &str| -> Option<String> {
            engine
                .read_table_browse_preference(profile_id, database.to_owned(), table.to_owned())
                .expect("isolated read")?
                .filters
                .first()
                .map(|filter| filter.column.clone())
        };
        assert_eq!(
            read(first.id.clone(), "tenant_a", "orders").as_deref(),
            Some("alpha")
        );
        assert_eq!(
            read(first.id.clone(), "tenant_a", "customers").as_deref(),
            Some("beta")
        );
        assert_eq!(
            read(second.id, "tenant_a", "orders").as_deref(),
            Some("gamma")
        );
        assert!(read(first.id, "tenant_b", "orders").is_none());
    }

    #[test]
    fn table_browse_preference_ffi_rejects_unknown_profiles_and_invalid_names() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        assert!(matches!(
            engine.read_table_browse_preference(
                "missing-profile".to_owned(),
                "tenant_a".to_owned(),
                "orders".to_owned()
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.save_table_browse_preference(
                "missing-profile".to_owned(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
                TableBrowsePreferenceRecord {
                    filters: Vec::new(),
                    sort: None,
                },
            ),
            Err(ExplorerError::ProfileNotFound)
        ));

        let profile = engine.save_profile(input("")).expect("profile saves");
        for bad_table in ["", " padded", "with\0nul", &"x".repeat(65)] {
            assert!(
                engine
                    .save_table_browse_preference(
                        profile.id.clone(),
                        "tenant_a".to_owned(),
                        bad_table.to_owned(),
                        TableBrowsePreferenceRecord {
                            filters: Vec::new(),
                            sort: None,
                        },
                    )
                    .is_err(),
                "invalid table name must be rejected"
            );
        }
        assert!(engine
            .read_table_browse_preference(profile.id, " invalid ".to_owned(), "orders".to_owned())
            .is_err());
    }

    fn fixture_columns() -> Vec<ColumnDescription> {
        vec![
            ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: "PRI".to_owned(),
                is_auto_increment: true,
            },
            ColumnDescription {
                name: "status".to_owned(),
                data_type: "varchar(32)".to_owned(),
                nullable: true,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    #[test]
    fn schema_cache_helpers_write_read_and_invalidate_round_trip() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        assert_eq!(
            engine
                .read_cached_columns(&profile.id, "tenant_a", "orders")
                .expect("cache read should succeed"),
            None
        );

        let columns = fixture_columns();
        engine
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns, None, &[])
            .expect("cache write should succeed");
        assert_eq!(
            engine
                .read_cached_columns(&profile.id, "tenant_a", "orders")
                .expect("cache read should succeed"),
            Some(columns)
        );

        engine
            .invalidate_cached_columns(&profile.id, "tenant_a", "orders")
            .expect("cache invalidate should succeed");
        assert_eq!(
            engine
                .read_cached_columns(&profile.id, "tenant_a", "orders")
                .expect("cache read should succeed"),
            None
        );
    }

    #[test]
    fn missing_table_lookups_are_never_persisted() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        engine
            .write_cached_schema(&profile.id, "tenant_a", "orders", &[], None, &[])
            .expect("an empty description is skipped, not treated as an error");

        assert!(engine
            .store
            .lock()
            .unwrap()
            .table_schema_cache()
            .read(&ConnectionProfileId::new(&profile.id), "tenant_a", "orders")
            .expect("cache read should succeed")
            .is_none());
    }

    #[test]
    fn legacy_empty_schema_rows_read_as_misses() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        engine
            .store
            .lock()
            .unwrap()
            .table_schema_cache()
            .write(
                &ConnectionProfileId::new(&profile.id),
                "tenant_a",
                "orders",
                &CachedTableSchema {
                    columns: Vec::new(),
                    stats: None,
                    indexes: Vec::new(),
                },
            )
            .expect("legacy empty row can be written directly");

        assert_eq!(
            engine
                .read_cached_columns(&profile.id, "tenant_a", "orders")
                .expect("cache read should succeed"),
            None
        );
    }

    #[test]
    fn schema_memo_serves_repeat_reads_and_explicit_invalidation_refreshes() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let columns_a = fixture_columns();
        engine
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns_a, None, &[])
            .expect("cache write should succeed");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );

        let first = engine
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("first read should succeed")
            .expect("durable cache should resolve columns");
        assert_eq!(first.as_slice(), &columns_a);
        assert!(engine
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&key));

        // This engine's own rewrite never bumps its connection's data_version,
        // so the memo must keep serving the first resolution.
        let mut columns_b = fixture_columns();
        columns_b[1].data_type = "varchar(64)".to_owned();
        engine
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns_b, None, &[])
            .expect("cache rewrite should succeed");
        let second = engine
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("second read should succeed")
            .expect("memo hit should resolve without SQLite");
        assert_eq!(second.as_slice(), &columns_a);

        // Explicit invalidation drops both the memo entry and the durable row,
        // so the next read reports a miss and a live fetch would run.
        engine
            .invalidate_cached_columns(&profile.id, "tenant_a", "orders")
            .expect("invalidate should succeed");
        assert_eq!(
            engine
                .cached_columns(&key, &profile.id, "tenant_a", "orders")
                .expect("post-invalidation read should succeed"),
            None
        );
    }

    #[test]
    fn foreign_key_memo_serves_cached_targets_and_drops_unknown_columns() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let keys = vec![ForeignKeyDescription {
            column: "customer_id".to_owned(),
            referenced_table: "customers".to_owned(),
            referenced_column: "id".to_owned(),
        }];
        let version = engine.current_data_version().expect("data version");
        engine.schema_memo.lock().unwrap().insert_foreign_keys(
            &key,
            Arc::new(keys.clone()),
            version,
        );

        let found = engine
            .cached_foreign_key(&profile.id, "tenant_a", "orders", "customer_id")
            .expect("cached FK target");
        assert_eq!(found.referenced_table, "customers");
        assert_eq!(found.referenced_column, "id");
        assert!(engine
            .cached_foreign_key(&profile.id, "tenant_a", "orders", "notes")
            .is_none());
        assert!(engine
            .cached_foreign_key(&profile.id, "tenant_a", "other", "customer_id")
            .is_none());
        assert!(engine
            .cached_foreign_key("other-profile", "tenant_a", "orders", "customer_id")
            .is_none());
    }

    #[test]
    fn foreign_key_memo_invalidates_with_the_schema_tier() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine opens");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine opens");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let version = engine1.current_data_version().expect("data version");
        engine1.schema_memo.lock().unwrap().insert_foreign_keys(
            &key,
            Arc::new(vec![ForeignKeyDescription {
                column: "customer_id".to_owned(),
                referenced_table: "customers".to_owned(),
                referenced_column: "id".to_owned(),
            }]),
            version,
        );
        assert!(engine1
            .cached_foreign_key(&profile.id, "tenant_a", "orders", "customer_id")
            .is_some());

        let columns = fixture_columns();
        engine2
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns, None, &[])
            .expect("second engine writes schema");
        assert!(
            engine1
                .cached_foreign_key(&profile.id, "tenant_a", "orders", "customer_id")
                .is_none(),
            "external write must drop stale FK metadata"
        );

        engine1
            .schema_memo
            .lock()
            .unwrap()
            .retain_profile(&profile.id);
        engine1
            .schema_memo
            .lock()
            .unwrap()
            .retain_database(&profile.id, "tenant_a");
    }

    #[test]
    fn schema_memo_discards_entries_after_another_connection_writes() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");

        let columns_a = fixture_columns();
        engine1
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns_a, None, &[])
            .expect("cache write should succeed");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let first = engine1
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("first read should succeed")
            .expect("durable cache should resolve columns");
        assert_eq!(first.as_slice(), &columns_a);

        // A separate connection committing to the same store file must be
        // detected through PRAGMA data_version so stale memo entries can never
        // mask fresher durable data written by another process or engine.
        let mut columns_b = fixture_columns();
        columns_b[0].data_type = "bigint unsigned".to_owned();
        engine2
            .write_cached_schema(&profile.id, "tenant_a", "orders", &columns_b, None, &[])
            .expect("external cache write should succeed");

        let second = engine1
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("second read should succeed")
            .expect("refreshed durable cache should resolve columns");
        assert_eq!(
            second.as_slice(),
            &columns_b,
            "memo must not serve pre-external-write columns"
        );
    }

    #[test]
    fn schema_memo_caps_entry_count() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        for index in 0..SCHEMA_MEMO_MAX_ENTRIES + 16 {
            engine
                .remember_columns(
                    &(
                        format!("profile-{index}"),
                        "tenant_a".to_owned(),
                        "orders".to_owned(),
                    ),
                    Arc::new(Vec::new()),
                )
                .expect("memo insert should succeed");
        }

        assert!(engine.schema_memo.lock().unwrap().entries.len() <= SCHEMA_MEMO_MAX_ENTRIES);
    }

    fn primary_key_fixture() -> Vec<String> {
        vec!["tenant_id".to_owned(), "id".to_owned()]
    }

    #[test]
    fn primary_key_memo_invalidates_with_columns_and_profile() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );

        engine
            .remember_primary_keys(&key, Arc::new(primary_key_fixture()))
            .expect("memo insert should succeed");
        assert!(engine
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .contains_key(&key));

        // Explicit schema invalidation drops the PK entry alongside columns.
        engine
            .invalidate_cached_columns(&profile.id, "tenant_a", "orders")
            .expect("invalidate should succeed");
        assert!(!engine
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .contains_key(&key));

        // A profile re-save clears every memo entry for the profile.
        engine
            .remember_primary_keys(&key, Arc::new(primary_key_fixture()))
            .expect("memo insert should succeed");
        let mut edited = input("");
        edited.name = "Renamed".to_owned();
        edited.replace_saved_password = false;
        engine.save_profile(edited).expect("profile re-save");
        assert!(!engine
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .contains_key(&key));

        // Deleting the profile clears them as well.
        engine
            .remember_primary_keys(&key, Arc::new(primary_key_fixture()))
            .expect("memo insert should succeed");
        assert!(engine.delete_profile(profile.id.clone()).expect("delete"));
        assert!(!engine
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .contains_key(&key));
    }

    #[test]
    fn primary_key_memo_discards_entries_after_another_connection_writes() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );

        engine1
            .remember_primary_keys(&key, Arc::new(primary_key_fixture()))
            .expect("memo insert should succeed");
        engine2
            .write_cached_schema(
                &profile.id,
                "tenant_a",
                "orders",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("external cache write should succeed");

        // The next epoch-checked memo access must observe the external write
        // and drop the PK entry before it can mask fresher metadata.
        engine1
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("epoch-checked read should succeed");
        assert!(!engine1
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .contains_key(&key));
    }

    fn catalog_tables(tables: &[&str]) -> CachedTableCatalog {
        CachedTableCatalog {
            tables: tables.iter().map(|table| (*table).to_owned()).collect(),
            has_more: false,
        }
    }

    #[test]
    fn table_catalog_memo_serves_repeat_reads_and_explicit_invalidation_refreshes() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");

        let tables_a = vec!["orders".to_owned()];
        engine
            .write_cached_table_catalog(&profile.id, "tenant_a", &tables_a, false)
            .expect("cache write should succeed");

        let first = engine
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("first read should succeed")
            .expect("durable cache should resolve catalog");
        assert_eq!(first.tables, tables_a);
        let memo_key = (profile.id.clone(), "tenant_a".to_owned());
        assert!(engine
            .table_catalog_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&memo_key));

        // This engine's own rewrite never bumps its connection's data_version,
        // so the memo must keep serving the first resolution.
        let tables_b = vec!["orders".to_owned(), "customers".to_owned()];
        engine
            .write_cached_table_catalog(&profile.id, "tenant_a", &tables_b, false)
            .expect("cache rewrite should succeed");
        let second = engine
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("second read should succeed")
            .expect("memo hit should resolve without SQLite decode");
        assert_eq!(second.tables, tables_a);

        // Explicit invalidation drops both the memo entry and the durable row,
        // so the next read reports a miss and a live fetch would run.
        engine
            .invalidate_cached_table_catalog(&profile.id, "tenant_a")
            .expect("invalidate should succeed");
        assert_eq!(
            engine
                .cached_table_catalog(&profile.id, "tenant_a")
                .expect("post-invalidation read should succeed"),
            None
        );
    }

    #[test]
    fn table_catalog_memo_discards_entries_after_another_connection_writes() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");

        let tables_a = vec!["orders".to_owned()];
        engine1
            .write_cached_table_catalog(&profile.id, "tenant_a", &tables_a, false)
            .expect("cache write should succeed");
        let first = engine1
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("first read should succeed")
            .expect("durable cache should resolve catalog");
        assert_eq!(first.tables, tables_a);

        // A separate connection committing to the same store file must be
        // detected through PRAGMA data_version so stale memo entries can never
        // mask fresher durable data written by another process or engine.
        let tables_b = vec!["customers".to_owned()];
        engine2
            .write_cached_table_catalog(&profile.id, "tenant_a", &tables_b, true)
            .expect("external cache write should succeed");

        let second = engine1
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("second read should succeed")
            .expect("refreshed durable cache should resolve catalog");
        assert_eq!(
            second.tables, tables_b,
            "memo must not serve pre-external-write tables"
        );
    }

    #[test]
    fn table_catalog_memo_caps_entry_count() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        for index in 0..TABLE_CATALOG_MEMO_MAX_ENTRIES + 16 {
            engine
                .remember_table_catalog(
                    format!("profile-{index}"),
                    "tenant_a".to_owned(),
                    Arc::new(catalog_tables(&["orders"])),
                )
                .expect("memo insert should succeed");
        }

        assert!(
            engine.table_catalog_memo.lock().unwrap().entries.len()
                <= TABLE_CATALOG_MEMO_MAX_ENTRIES
        );
    }

    #[test]
    fn schema_memo_keeps_entries_built_against_the_current_version() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key_a = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let key_b = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "customers".to_owned(),
        );

        engine1
            .write_cached_schema(
                &profile.id,
                "tenant_a",
                "orders",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("cache write should succeed");
        let a_before = engine1
            .cached_columns(&key_a, &profile.id, "tenant_a", "orders")
            .expect("first read should succeed")
            .expect("durable cache should resolve columns");

        // An external connection bumps data_version and writes a second table.
        engine2
            .write_cached_schema(
                &profile.id,
                "tenant_a",
                "customers",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("external cache write should succeed");

        // Build a second entry against the new version without a prior read, so
        // the memo holds a mix of old and new stamps at once.
        engine1
            .remember_columns(&key_b, Arc::new(fixture_columns()))
            .expect("memo insert should succeed");
        let b_before = engine1
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .get(&key_b)
            .cloned()
            .expect("customers entry should be present");

        // The next read detects the version change. Only the stale orders entry
        // is rebuilt; the entry already stamped with the new version survives.
        engine1
            .cached_columns(&key_a, &profile.id, "tenant_a", "orders")
            .expect("post-bump read should succeed");
        let memo = engine1.schema_memo.lock().unwrap();
        let a_after = memo
            .entries
            .get(&key_a)
            .expect("stale entry must be rebuilt")
            .clone();
        let b_after = memo
            .entries
            .get(&key_b)
            .expect("fresh entry must survive")
            .clone();
        assert!(
            !Arc::ptr_eq(&a_before, &a_after),
            "stale entry must be rebuilt"
        );
        assert!(
            Arc::ptr_eq(&b_before, &b_after),
            "fresh entry must not be rebuilt"
        );
    }

    #[test]
    fn table_catalog_memo_keeps_entries_built_against_the_current_version() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key_a = (profile.id.clone(), "tenant_a".to_owned());
        let key_b = (profile.id.clone(), "tenant_b".to_owned());

        engine1
            .write_cached_table_catalog(&profile.id, "tenant_a", &["orders".to_owned()], false)
            .expect("cache write should succeed");
        let a_before = engine1
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("first read should succeed")
            .expect("durable cache should resolve catalog");

        engine2
            .write_cached_table_catalog(&profile.id, "tenant_b", &["customers".to_owned()], false)
            .expect("external cache write should succeed");

        engine1
            .remember_table_catalog(
                profile.id.clone(),
                "tenant_b".to_owned(),
                Arc::new(catalog_tables(&["customers"])),
            )
            .expect("memo insert should succeed");
        let b_before = engine1
            .table_catalog_memo
            .lock()
            .unwrap()
            .entries
            .get(&key_b)
            .cloned()
            .expect("tenant_b entry should be present");

        engine1
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("post-bump read should succeed");
        let memo = engine1.table_catalog_memo.lock().unwrap();
        let a_after = memo
            .entries
            .get(&key_a)
            .expect("stale entry must be rebuilt")
            .clone();
        let b_after = memo
            .entries
            .get(&key_b)
            .expect("fresh entry must survive")
            .clone();
        assert!(
            !Arc::ptr_eq(&a_before, &a_after),
            "stale entry must be rebuilt"
        );
        assert!(
            Arc::ptr_eq(&b_before, &b_after),
            "fresh entry must not be rebuilt"
        );
    }

    #[test]
    fn completion_memo_drops_stale_generations_and_caches_current() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        engine
            .write_cached_table_catalog(&profile.id, "tenant_a", &["orders".to_owned()], false)
            .expect("catalog write should succeed");

        let first = engine
            .complete_sql(
                profile.id.clone(),
                "tenant_a".to_owned(),
                String::new(),
                0,
                None,
            )
            .expect("completion should succeed");
        assert_eq!(engine.completion_memo.lock().unwrap().entries.len(), 1);
        let after_first = engine.schema_generation.load(Ordering::Acquire);

        // A schema change bumps the generation; every completion built against
        // the older generation is dropped so no stale candidate can be served.
        engine.bump_schema_generation();
        assert_eq!(
            engine.schema_generation.load(Ordering::Acquire),
            after_first + 1
        );
        assert!(engine.completion_memo.lock().unwrap().entries.is_empty());

        let second = engine
            .complete_sql(
                profile.id.clone(),
                "tenant_a".to_owned(),
                String::new(),
                0,
                None,
            )
            .expect("completion should succeed");
        assert_eq!(first, second, "completion result must be unchanged");
        let memo = engine.completion_memo.lock().unwrap();
        assert_eq!(memo.entries.len(), 1);
        assert!(memo
            .entries
            .keys()
            .any(|(_, _, generation)| *generation == after_first + 1));
    }

    #[test]
    fn completion_memo_lookup_matches_borrowed_fields_without_owned_keys() {
        let mut memo = CompletionMemo::default();
        let expected = Arc::new(vec![SqlCompletionRecord {
            kind: SqlCompletionKind::Table,
            label: "orders".to_owned(),
            detail: String::new(),
        }]);
        memo.entries.insert(
            ("profile".to_owned(), "tenant".to_owned(), 3),
            CompletionCacheEntry {
                data_version: 7,
                sql_text: "SELECT ".to_owned(),
                caret: 2,
                active_table: Some("orders".to_owned()),
                result: Arc::clone(&expected),
            },
        );
        let found = memo
            .lookup("profile", "tenant", 3, 7, "SELECT ", 2, Some("orders"))
            .expect("borrowed lookup must hit");
        assert_eq!(*found, *expected);
        assert!(memo
            .lookup("profile", "tenant", 4, 7, "SELECT ", 2, Some("orders"))
            .is_none());
        assert!(memo
            .lookup("profile", "tenant", 3, 8, "SELECT ", 2, Some("orders"))
            .is_none());
        assert!(memo
            .lookup("profile", "tenant", 3, 7, "SELECT  ", 2, Some("orders"))
            .is_none());
    }

    #[test]
    fn table_catalog_memo_evicts_least_recently_used_entry() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        for index in 0..TABLE_CATALOG_MEMO_MAX_ENTRIES {
            engine
                .remember_table_catalog(
                    format!("profile-{index}"),
                    "tenant_a".to_owned(),
                    Arc::new(catalog_tables(&["orders"])),
                )
                .expect("memo insert should succeed");
        }
        {
            let mut memo = engine.table_catalog_memo.lock().unwrap();
            memo.touch(&("profile-0".to_owned(), "tenant_a".to_owned()));
        }
        engine
            .remember_table_catalog(
                "profile-new".to_owned(),
                "tenant_a".to_owned(),
                Arc::new(catalog_tables(&["orders"])),
            )
            .expect("insert after full should succeed");

        let memo = engine.table_catalog_memo.lock().unwrap();
        assert_eq!(memo.entries.len(), TABLE_CATALOG_MEMO_MAX_ENTRIES);
        assert!(
            !memo
                .entries
                .contains_key(&("profile-1".to_owned(), "tenant_a".to_owned())),
            "profile-1 was the least recently used and must be evicted"
        );
        assert!(memo
            .entries
            .contains_key(&("profile-0".to_owned(), "tenant_a".to_owned())));
        assert!(memo
            .entries
            .contains_key(&("profile-new".to_owned(), "tenant_a".to_owned())));
    }

    #[test]
    fn schema_memo_evicts_least_recently_used_entry() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        for index in 0..SCHEMA_MEMO_MAX_ENTRIES {
            engine
                .remember_columns(
                    &(
                        format!("profile-{index}"),
                        "tenant_a".to_owned(),
                        "orders".to_owned(),
                    ),
                    Arc::new(fixture_columns()),
                )
                .expect("memo insert should succeed");
        }
        {
            let mut memo = engine.schema_memo.lock().unwrap();
            memo.touch(&(
                "profile-0".to_owned(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
            ));
        }
        engine
            .remember_columns(
                &(
                    "profile-new".to_owned(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                ),
                Arc::new(fixture_columns()),
            )
            .expect("insert after full should succeed");

        let memo = engine.schema_memo.lock().unwrap();
        assert_eq!(memo.entries.len(), SCHEMA_MEMO_MAX_ENTRIES);
        assert!(!memo.entries.contains_key(&(
            "profile-1".to_owned(),
            "tenant_a".to_owned(),
            "orders".to_owned()
        )));
        assert!(memo.entries.contains_key(&(
            "profile-0".to_owned(),
            "tenant_a".to_owned(),
            "orders".to_owned()
        )));
        assert!(memo.entries.contains_key(&(
            "profile-new".to_owned(),
            "tenant_a".to_owned(),
            "orders".to_owned()
        )));
    }

    #[test]
    fn stale_stamped_memo_entries_are_revalidated_not_served_forever() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );

        // Capture the version before the durable read, as the fixed code does.
        let read_version = engine1.current_data_version().expect("version should read");
        let mut stale_columns = fixture_columns();
        stale_columns[0].data_type = "stale-type".to_owned();
        engine1
            .remember_columns_stamped(&key, Arc::new(stale_columns.clone()), read_version)
            .expect("stamped insert should succeed");
        engine1
            .remember_primary_keys_stamped(
                &key,
                Arc::new(vec!["stale-pk".to_owned()]),
                read_version,
            )
            .expect("stamped insert should succeed");

        // Another engine commits a newer version of the same row.
        let mut fresh_columns = fixture_columns();
        fresh_columns[0].data_type = "fresh-type".to_owned();
        engine2
            .write_cached_schema(&profile.id, "tenant_a", "orders", &fresh_columns, None, &[])
            .expect("external write should succeed");

        // A stale-stamped entry must be dropped, not served indefinitely.
        let resolved = engine1
            .cached_columns(&key, &profile.id, "tenant_a", "orders")
            .expect("read should succeed")
            .expect("durable cache should resolve columns");
        assert_eq!(resolved.as_slice(), &fresh_columns);
        assert!(engine1
            .schema_memo
            .lock()
            .unwrap()
            .primary_keys
            .get(&key)
            .is_none_or(|keys| keys.as_slice() != ["stale-pk"]));
    }

    #[test]
    fn stale_stamped_table_catalog_entry_is_revalidated_not_served_forever() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let path_string = state_path.to_string_lossy().into_owned();
        let engine1 = ExplorerEngine::open(path_string.clone()).expect("first engine should open");
        let engine2 = ExplorerEngine::open(path_string).expect("second engine should open");
        let profile = engine1.save_profile(input("")).expect("profile saves");
        let key = (profile.id.clone(), "tenant_a".to_owned());

        let read_version = engine1.current_data_version().expect("version should read");
        engine1
            .remember_table_catalog_stamped(
                profile.id.clone(),
                "tenant_a".to_owned(),
                Arc::new(catalog_tables(&["stale-table"])),
                read_version,
            )
            .expect("stamped insert should succeed");

        engine2
            .write_cached_table_catalog(&profile.id, "tenant_a", &["fresh-table".to_owned()], false)
            .expect("external write should succeed");

        let resolved = engine1
            .cached_table_catalog(&profile.id, "tenant_a")
            .expect("read should succeed")
            .expect("durable cache should resolve catalog");
        assert_eq!(resolved.tables, vec!["fresh-table".to_owned()]);
        assert!(engine1
            .table_catalog_memo
            .lock()
            .unwrap()
            .entries
            .get(&key)
            .is_some_and(|catalog| catalog.tables == vec!["fresh-table".to_owned()]));
    }

    #[test]
    fn session_cache_hit_and_restore_preserve_page_bytes() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let page = tiny_page(11);
        cache.insert(key.clone(), input.clone(), Arc::new(page.clone()));

        let hit = cache
            .matching_page(&key, &input)
            .expect("identical request must hit");
        assert_eq!(*hit, page, "hit must return the stored page unchanged");

        let restored = cache.restore(&key).expect("session should restore");
        assert_eq!(restored.input, input);
        assert_eq!(restored.page, page);

        cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(12)));
        let replaced = cache
            .matching_page(&key, &input)
            .expect("same request must still hit");
        assert_eq!(*replaced, tiny_page(12));
    }

    #[test]
    fn session_insert_with_precomputed_estimate_matches_normal_insert() {
        let key = plain_key("tab-precomputed");
        let input = bare_browse_input(0);
        let page = rich_columns_page(13);
        let bytes = estimate_table_session_bytes(&key, &input, &page);

        let mut normal = TableSessionCache::default();
        let mut precomputed = TableSessionCache::default();
        let normal_evictions = normal.insert(key.clone(), input.clone(), Arc::new(page.clone()));
        let precomputed_evictions = precomputed.insert_with_estimated_bytes(
            key.clone(),
            input.clone(),
            Arc::new(page.clone()),
            bytes,
        );
        assert_eq!(normal_evictions, precomputed_evictions);
        assert_eq!(normal.stored_bytes, precomputed.stored_bytes);
        assert_eq!(normal.restore(&key), precomputed.restore(&key));
    }

    #[test]
    fn app_settings_round_trip_and_reject_oversized_values() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");

        assert_eq!(
            engine
                .read_app_setting("startup.mode".to_owned())
                .expect("missing setting reads as none"),
            None
        );

        engine
            .write_app_setting("startup.mode".to_owned(), "resume".to_owned())
            .expect("setting write should succeed");
        engine
            .write_app_setting("session.tabs".to_owned(), "[]".to_owned())
            .expect("second setting write should succeed");
        assert_eq!(
            engine
                .read_app_setting("startup.mode".to_owned())
                .expect("setting read should succeed"),
            Some("resume".to_owned())
        );
        assert_eq!(
            engine
                .read_app_setting("session.tabs".to_owned())
                .expect("setting read should succeed"),
            Some("[]".to_owned())
        );

        let oversized = "x".repeat(MAX_APP_SETTING_VALUE_BYTES + 1);
        assert!(engine
            .write_app_setting("session.tabs".to_owned(), oversized)
            .is_err());
        assert!(engine
            .write_app_setting(String::new(), "v".to_owned())
            .is_err());
    }

    #[test]
    fn set_profile_folder_moves_only_the_folder() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let saved = engine
            .save_profile(ConnectionProfileInput {
                id: "moving-profile".into(),
                name: "Moving".into(),
                host: "db.example.test".into(),
                port: 3306,
                username: "reader".into(),
                password: "secret".into(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadWrite,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("profile saves");

        assert!(engine
            .set_profile_folder(saved.id.clone(), Some("Staging".into()))
            .expect("folder move succeeds"));
        let moved = engine
            .list_profiles()
            .expect("profiles list")
            .into_iter()
            .find(|profile| profile.id == saved.id)
            .expect("moved profile");
        assert_eq!(moved.folder.as_deref(), Some("Staging"));
        assert_eq!(moved.access_mode, ProfileAccessMode::ReadWrite);
        assert_eq!(moved.host, "db.example.test");

        assert!(engine
            .set_profile_folder(saved.id.clone(), Some(" Stage ".into()))
            .is_err());
        assert!(engine.set_profile_folder(String::new(), None).is_err());
    }

    #[test]
    fn save_profile_invalidates_previously_cached_schema() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        engine
            .write_cached_schema(
                &profile.id,
                "tenant_a",
                "orders",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("cache write should succeed");
        assert!(engine
            .read_cached_columns(&profile.id, "tenant_a", "orders")
            .expect("cache read should succeed")
            .is_some());

        let mut edited = input("");
        edited.name = "Renamed".to_owned();
        edited.replace_saved_password = false;
        engine.save_profile(edited).expect("profile re-save");

        assert_eq!(
            engine
                .read_cached_columns(&profile.id, "tenant_a", "orders")
                .expect("cache read should succeed"),
            None
        );
    }

    #[test]
    fn browse_input_maps_to_bounded_domain_request() {
        let request = browse_request(TableBrowseInput {
            offset: 50,
            page_size: BrowsePageSize::Fifty,
            sort: Some(TableSortInput {
                column: "created_at".to_owned(),
                direction: TableSortDirection::Descending,
            }),
            filters: vec![TableFilterInput {
                column: "email".to_owned(),
                operator: TableFilterOperator::Contains,
                value: Some("example".to_owned()),
                second_value: None,
            }],
            default_sort: None,
        });

        assert_eq!(request.offset, 50);
        assert_eq!(request.page_size, 50);
        assert_eq!(
            request.sort.expect("sort").direction,
            my_dbms_domain::SortDirection::Descending
        );
        assert_eq!(
            request.filters[0].operator,
            my_dbms_domain::FilterOperator::Contains
        );
    }

    #[test]
    fn table_session_cache_restores_latest_request_and_isolates_tabs() {
        let input = TableBrowseInput {
            offset: 25,
            page_size: BrowsePageSize::Fifty,
            sort: Some(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Descending,
            }),
            filters: vec![TableFilterInput {
                column: "status".to_owned(),
                operator: TableFilterOperator::Equal,
                value: Some("open".to_owned()),
                second_value: None,
            }],
            default_sort: None,
        };
        let page = TablePageRecord {
            columns: Some(Vec::new()),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["cached".to_owned()],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 25,
            page_size: 50,
            has_more: true,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count: 1,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        };
        let key = TableSessionKey {
            session_id: "tab-a".to_owned(),
            profile_id: "profile".to_owned(),
            database: "tenant_a".to_owned(),
            table: "orders".to_owned(),
        };
        let other_tab_key = TableSessionKey {
            session_id: "tab-b".to_owned(),
            ..key.clone()
        };
        let mut cache = TableSessionCache::default();

        cache.insert(key.clone(), input.clone(), Arc::new(page.clone()));

        assert_eq!(cache.matching_page(&key, &input).as_deref(), Some(&page));
        assert!(cache.matching_page(&other_tab_key, &input).is_none());
        let restored = cache.restore(&key).expect("session should restore");
        assert_eq!(restored.input, input);
        assert_eq!(restored.page, page);
    }

    fn assert_exported_browse_controls(
        engine: &ExplorerEngine,
        profile_id: &str,
        database: &str,
        table: &str,
        first_page: &TablePageRecord,
    ) {
        let first_column = first_page
            .columns
            .as_ref()
            .and_then(|columns| columns.first())
            .expect("columns")
            .name
            .clone();
        let filtered_sorted = engine
            .browse_page(
                profile_id.to_owned(),
                database.to_owned(),
                table.to_owned(),
                TableBrowseInput {
                    offset: 0,
                    page_size: BrowsePageSize::TwentyFive,
                    sort: Some(TableSortInput {
                        column: first_column.clone(),
                        direction: TableSortDirection::Ascending,
                    }),
                    filters: vec![TableFilterInput {
                        column: first_column.clone(),
                        operator: TableFilterOperator::IsNotNull,
                        value: None,
                        second_value: None,
                    }],
                    default_sort: None,
                },
                None,
            )
            .expect("exported sort and filter should succeed");
        assert_eq!(filtered_sorted.offset, 0);
        assert!(filtered_sorted.row_count <= 25);

        if first_page.has_more {
            let next_page = engine
                .browse_page(
                    profile_id.to_owned(),
                    database.to_owned(),
                    table.to_owned(),
                    TableBrowseInput {
                        offset: 25,
                        page_size: BrowsePageSize::TwentyFive,
                        sort: Some(TableSortInput {
                            column: first_column,
                            direction: TableSortDirection::Ascending,
                        }),
                        filters: Vec::new(),
                        default_sort: None,
                    },
                    None,
                )
                .expect("exported next page should succeed");
            assert_eq!(next_page.offset, 25);
            assert!(next_page.row_count <= 25);
        }
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    #[allow(clippy::too_many_lines)]
    fn live_tunnel_profile_round_trips_through_exported_engine() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let database = std::env::var("MYSQL_TEST_DATABASE").expect("database must be set");
        let mut profile = input("");
        profile.name = "automation - stage 4".to_owned();
        profile.host = std::env::var("MYSQL_TEST_HOST").expect("host must be set");
        profile.port = std::env::var("MYSQL_TEST_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3306);
        // Tunnel-style setups authenticate without credentials; the harness
        // container supplies them through MYSQL_TEST_USERNAME/PASSWORD.
        profile.username = std::env::var("MYSQL_TEST_USERNAME").unwrap_or_default();
        profile.password = std::env::var("MYSQL_TEST_PASSWORD").unwrap_or_default();
        profile.tls_mode = ProfileTlsMode::Disabled;
        profile.access_mode = ProfileAccessMode::ReadWrite;
        profile.default_database = Some(database.clone());

        test_draft_connection(profile.clone()).expect("draft connection should succeed");
        let saved = engine
            .save_profile(profile.clone())
            .expect("profile should save");
        assert_eq!(saved.default_database.as_deref(), Some(database.as_str()));
        let databases = engine
            .search_databases(saved.id.clone(), Some(database.clone()))
            .expect("database search should succeed");
        assert!(databases.contains(&database));
        let database_catalog = engine
            .search_database_catalog(saved.id.clone(), Some(database.clone()), false)
            .expect("database catalog should succeed");
        assert!(database_catalog.databases.contains(&database));
        assert!(!database_catalog.has_more);
        assert_eq!(
            engine
                .resolve_database(saved.id.clone(), database.clone())
                .expect("exact database lookup should succeed"),
            Some(database.clone())
        );
        let tables = engine
            .list_tables(saved.id.clone(), database.clone())
            .expect("table listing should succeed");
        let table_catalog = engine
            .table_catalog(saved.id.clone(), database.clone(), false)
            .expect("table catalog should succeed");
        assert_eq!(table_catalog.tables, tables);
        assert!(!table_catalog.has_more);
        let table = tables.first().expect("database should contain a table");
        assert!(!engine
            .describe_table(saved.id.clone(), database.clone(), table.clone())
            .expect("table description should succeed")
            .is_empty());
        assert_eq!(engine.explorers.lock().expect("cache lock").len(), 1);
        engine
            .invalidate_explorer(&saved.id)
            .expect("test should clear the cached pool");
        let first_page = engine
            .browse_first_page(saved.id.clone(), database.clone(), table.clone(), 25)
            .expect("bounded page should succeed");
        assert!(!first_page.pool_reused);
        assert!(first_page.row_count <= 25);
        assert!(first_page.row_count <= 25);
        assert_eq!(
            first_page.column_count as usize,
            first_page.column_chunks.len()
        );
        assert_eq!(
            first_page.column_count as usize,
            first_page.columns.as_ref().map_or(0, Vec::len)
        );
        assert_eq!(first_page.offset, 0);
        assert_eq!(first_page.page_size, 25);
        // `describe_table` above already populated the schema cache, so this
        // page load should skip the `information_schema.columns` query.
        assert_eq!(first_page.metadata_ms, 0);

        let refreshed = engine
            .refresh_table_schema(saved.id.clone(), database.clone(), table.clone())
            .expect("schema refresh should succeed");
        assert!(!refreshed.is_empty());

        let second_page = engine
            .browse_page(
                saved.id.clone(),
                database.clone(),
                table.clone(),
                TableBrowseInput {
                    offset: 0,
                    page_size: BrowsePageSize::TwentyFive,
                    sort: None,
                    filters: Vec::new(),
                    default_sort: None,
                },
                None,
            )
            .expect("second bounded page should succeed");
        assert!(second_page.pool_reused);

        assert_exported_browse_controls(&engine, &saved.id, &database, table, &first_page);

        engine.save_profile(profile).expect("profile should resave");
        assert!(engine.explorers.lock().expect("cache lock").is_empty());

        engine
            .search_databases(saved.id.clone(), Some(database))
            .expect("cache should repopulate");
        assert_eq!(engine.explorers.lock().expect("cache lock").len(), 1);
        assert!(engine
            .delete_profile(saved.id)
            .expect("profile should delete"));
        assert!(engine.explorers.lock().expect("cache lock").is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn column_chunks_reconstruct_mixed_type_rows_exactly() {
        use my_dbms_connectors::TableCellValue as V;

        fn bit(bitmap: &[u8], index: usize) -> bool {
            bitmap
                .get(index / 8)
                .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
        }

        let rows = vec![
            vec![
                V::Null,
                V::Text {
                    value: "kept".to_owned(),
                    truncated: false,
                },
                V::Bytes {
                    value: b"ab".to_vec(),
                    truncated: false,
                },
                V::SignedInteger(-7),
                V::FloatingPoint(1.5),
                V::Boolean(true),
                V::Decimal("12.34".to_owned()),
                V::Date("2026-08-22".to_owned()),
                V::Time("10:20:30".to_owned()),
                V::Json {
                    value: "{\"a\":1}".to_owned(),
                    truncated: false,
                },
            ],
            vec![
                V::Null,
                V::Text {
                    value: "long".to_owned(),
                    truncated: true,
                },
                V::Null,
                V::SignedInteger(9),
                V::Null,
                V::Boolean(false),
                V::Null,
                V::Date("2026-08-23".to_owned()),
                V::Time("23:59:59".to_owned()),
                V::Json {
                    value: "big".to_owned(),
                    truncated: true,
                },
            ],
            vec![
                V::SignedInteger(42),
                V::Null,
                V::Bytes {
                    value: Vec::new(),
                    truncated: true,
                },
                V::Null,
                V::FloatingPoint(-0.25),
                V::Null,
                V::Decimal("-1.50".to_owned()),
                V::Date("1970-01-01".to_owned()),
                V::Null,
                V::Null,
            ],
        ];
        let chunks = column_chunks(rows.clone());

        assert_eq!(chunks.len(), 10);
        let expected_kinds = [
            ColumnKind::SignedInteger,
            ColumnKind::Text,
            ColumnKind::Bytes,
            ColumnKind::SignedInteger,
            ColumnKind::FloatingPoint,
            ColumnKind::Boolean,
            ColumnKind::Decimal,
            ColumnKind::Date,
            ColumnKind::Time,
            ColumnKind::Json,
        ];
        assert_eq!(
            chunks.iter().map(|chunk| chunk.kind).collect::<Vec<_>>(),
            expected_kinds
        );

        for (chunk, kind) in chunks.iter().zip(expected_kinds) {
            assert_eq!(chunk.null_bitmap.len(), 1, "{kind:?} bitmap covers 3 rows");
            let populated_vectors = usize::from(!chunk.int64_values.is_empty())
                + usize::from(!chunk.float64_values.is_empty())
                + usize::from(!chunk.string_values.is_empty())
                + usize::from(!chunk.binary_values.is_empty());
            assert_eq!(
                populated_vectors,
                usize::from(kind != ColumnKind::Null),
                "{kind:?} populates exactly one value vector"
            );
        }

        let text = &chunks[1];
        assert_eq!(text.null_bitmap[0], 0b100, "row index 1 is NULL, LSB-first");
        assert_eq!(text.string_values, ["kept", "long"]);
        assert_eq!(text.truncated_bitmap, [0b010]);

        let bytes_chunk = &chunks[2];
        assert_eq!(bytes_chunk.null_bitmap[0], 0b010);
        assert_eq!(bytes_chunk.binary_values, [b"ab".to_vec(), Vec::new()]);
        assert_eq!(bytes_chunk.truncated_bitmap, [0b010]);

        // Every row reconstructs exactly from the chunk layout.
        let reconstructed: Vec<Vec<V>> = (0..rows.len())
            .map(|row_index| {
                chunks
                    .iter()
                    .map(|chunk| {
                        if bit(&chunk.null_bitmap, row_index) {
                            return V::Null;
                        }
                        let preceding_nulls = (0..=row_index)
                            .filter(|index| bit(&chunk.null_bitmap, *index))
                            .count();
                        let slot = row_index - preceding_nulls;
                        match chunk.kind {
                            ColumnKind::Null => V::Null,
                            ColumnKind::Boolean => V::Boolean(chunk.int64_values[slot] == 1),
                            ColumnKind::SignedInteger | ColumnKind::UnsignedInteger => {
                                V::SignedInteger(chunk.int64_values[slot])
                            }
                            ColumnKind::FloatingPoint => {
                                V::FloatingPoint(chunk.float64_values[slot])
                            }
                            ColumnKind::Decimal => V::Decimal(chunk.string_values[slot].clone()),
                            ColumnKind::Text => V::Text {
                                value: chunk.string_values[slot].clone(),
                                truncated: bit(&chunk.truncated_bitmap, slot),
                            },
                            ColumnKind::Bytes => V::Bytes {
                                value: chunk.binary_values[slot].clone(),
                                truncated: bit(&chunk.truncated_bitmap, slot),
                            },
                            ColumnKind::Date => V::Date(chunk.string_values[slot].clone()),
                            ColumnKind::DateTime => V::DateTime(chunk.string_values[slot].clone()),
                            ColumnKind::Time => V::Time(chunk.string_values[slot].clone()),
                            ColumnKind::Json => V::Json {
                                value: chunk.string_values[slot].clone(),
                                truncated: bit(&chunk.truncated_bitmap, slot),
                            },
                        }
                    })
                    .collect()
            })
            .collect();

        assert_eq!(reconstructed, rows);
    }

    fn session_key_parts(
        session_id: &str,
        profile_id: &str,
        database: &str,
        table: &str,
    ) -> TableSessionKey {
        TableSessionKey {
            session_id: session_id.to_owned(),
            profile_id: profile_id.to_owned(),
            database: database.to_owned(),
            table: table.to_owned(),
        }
    }

    fn plain_key(session_id: &str) -> TableSessionKey {
        session_key_parts(session_id, "profile", "tenant_a", "orders")
    }

    fn bare_browse_input(offset: u64) -> TableBrowseInput {
        TableBrowseInput {
            offset,
            page_size: BrowsePageSize::Fifty,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    fn text_chunk_page(schema_generation: u64, payload_bytes: usize) -> TablePageRecord {
        TablePageRecord {
            columns: None,
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["x".repeat(payload_bytes)],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 50,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 1,
            schema_generation,
            effective_sort: None,
        }
    }

    fn tiny_page(schema_generation: u64) -> TablePageRecord {
        text_chunk_page(schema_generation, 8)
    }

    fn sort(column: &str, descending: bool) -> TableSortInput {
        TableSortInput {
            column: column.to_owned(),
            direction: if descending {
                TableSortDirection::Descending
            } else {
                TableSortDirection::Ascending
            },
        }
    }

    #[test]
    fn multi_sort_is_part_of_retained_session_cache_identity() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-multi");
        let input = bare_browse_input(0);
        let extras = vec![sort("tenant_id", false), sort("event_time", true)];
        cache.insert_with_estimated_bytes_and_sorts(
            key.clone(),
            input.clone(),
            extras.clone(),
            Arc::new(tiny_page(7)),
            256,
        );

        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key, &input, None, &extras),
            Some(7),
            "the exact multi-sort request hits"
        );
        assert_eq!(
            cache.probe(&key, &input),
            None,
            "a single-sort caller must not reuse the multi-sort snapshot"
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key, &input, None, &extras[..1]),
            None,
            "a shorter sort list is a miss"
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(
                &key,
                &input,
                None,
                &[sort("event_time", true), sort("tenant_id", false)]
            ),
            None,
            "sort priority order is part of the identity"
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(
                &key,
                &input,
                None,
                &[sort("tenant_id", true), sort("event_time", true)]
            ),
            None,
            "a direction change is a miss"
        );
    }

    #[test]
    fn multi_sort_cache_is_per_tab_and_tracks_offset_and_filters() {
        let mut cache = TableSessionCache::default();
        let key_a = plain_key("tab-a");
        let key_b = plain_key("tab-b");
        let input = bare_browse_input(0);
        let extras = vec![sort("tenant_id", false), sort("event_time", true)];
        cache.insert_with_estimated_bytes_and_sorts(
            key_a.clone(),
            input.clone(),
            extras.clone(),
            Arc::new(tiny_page(3)),
            256,
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key_b, &input, None, &extras),
            None,
            "a different tab never shares a multi-sort snapshot"
        );

        let page_two = bare_browse_input(25);
        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key_a, &page_two, None, &extras),
            None,
            "a different offset is a new page"
        );
        cache.insert_with_estimated_bytes_and_sorts(
            key_a.clone(),
            page_two.clone(),
            extras.clone(),
            Arc::new(tiny_page(4)),
            256,
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key_a, &page_two, None, &extras),
            Some(4),
            "the newest page keeps the exact multi-sort identity"
        );
        assert_eq!(
            cache.probe_with_cursor_and_sorts(&key_a, &page_two, None, &extras[..1]),
            None,
            "a filter/sort change on the same offset is a miss"
        );
    }

    #[test]
    fn multi_sort_bytes_are_counted_without_changing_legacy_accounting() {
        assert_eq!(estimate_extra_sorts_bytes(&[]), 0);
        let extras = vec![sort("tenant_id", false), sort("event_time", true)];
        assert_eq!(
            estimate_extra_sorts_bytes(&extras),
            "tenant_id".len().saturating_add(32) + "event_time".len().saturating_add(32)
        );
    }

    #[test]
    fn shared_page_lowering_drops_known_columns_without_touching_cached_page() {
        let mut page = tiny_page(5);
        page.columns = Some(Vec::new());
        let cached = Arc::new(page.clone());
        let held = Arc::clone(&cached);

        let lowered = crate::shared_page_for_known_schema(Arc::clone(&cached), Some(5));
        assert_eq!(lowered.columns, None);
        assert_eq!(lowered.column_chunks, page.column_chunks);
        assert_eq!(held.columns, Some(Vec::new()), "cache copy stays intact");

        let unknown = crate::shared_page_for_known_schema(cached, Some(6));
        assert_eq!(unknown, page);
    }

    #[test]
    fn session_size_estimate_counts_bitmap_bytes_in_full() {
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let mut page = tiny_page(1);
        let base = estimate_table_session_bytes(&key, &input, &page);
        page.column_chunks[0].truncated_bitmap = vec![0u8; 4_096];
        let grown = estimate_table_session_bytes(&key, &input, &page);
        assert!(grown - base >= 4_096);
    }

    fn bitmap_heavy_page(
        schema_generation: u64,
        chunks: usize,
        bitmap_bytes_per_chunk: usize,
    ) -> TablePageRecord {
        let mut page = tiny_page(schema_generation);
        page.column_chunks = (0..chunks)
            .map(|_| ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: vec![0u8; bitmap_bytes_per_chunk],
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: vec![0u8; bitmap_bytes_per_chunk],
            })
            .collect();
        page.column_count = u32::try_from(chunks).expect("test chunk counts fit in u32");
        page
    }

    fn rich_columns_page(schema_generation: u64) -> TablePageRecord {
        let mut page = tiny_page(schema_generation);
        page.columns = Some(vec![TableColumnRecord {
            name: "id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: true,
        }]);
        page.offset = 25;
        page.has_more = true;
        page.connection_acquire_ms = 3;
        page.metadata_ms = 5;
        page.query_decode_ms = 7;
        page.pool_reused = true;
        page.effective_sort = Some(TableSortInput {
            column: "id".to_owned(),
            direction: TableSortDirection::Descending,
        });
        page
    }

    fn assert_non_column_fields_unchanged(lowered: &TablePageRecord, full: &TablePageRecord) {
        assert_eq!(lowered.column_chunks, full.column_chunks);
        assert_eq!(lowered.offset, full.offset);
        assert_eq!(lowered.page_size, full.page_size);
        assert_eq!(lowered.has_more, full.has_more);
        assert_eq!(lowered.row_count, full.row_count);
        assert_eq!(lowered.column_count, full.column_count);
        assert_eq!(lowered.schema_generation, full.schema_generation);
        assert_eq!(lowered.connection_acquire_ms, full.connection_acquire_ms);
        assert_eq!(lowered.metadata_ms, full.metadata_ms);
        assert_eq!(lowered.query_decode_ms, full.query_decode_ms);
        assert_eq!(lowered.pool_reused, full.pool_reused);
        assert_eq!(lowered.effective_sort, full.effective_sort);
    }

    #[test]
    fn restore_shared_matches_restore_without_mutating_cache_and_refreshes_recency() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let page = rich_columns_page(7);
        cache.insert(key.clone(), input.clone(), Arc::new(page.clone()));

        let (shared_input, shared_page) = cache
            .restore_shared(&key)
            .expect("restore_shared should hit the cached entry");
        let restored = cache
            .restore(&key)
            .expect("restore should hit the same cached entry");
        assert_eq!(shared_input, input);
        assert_eq!(restored.input, input);
        assert_eq!(*shared_page, page);
        assert_eq!(restored.page, page);

        let (shared_input_again, shared_page_again) = cache
            .restore_shared(&key)
            .expect("second restore_shared should hit again");
        assert_eq!(shared_input_again, shared_input);
        assert_eq!(*shared_page_again, *shared_page);
        assert_eq!(shared_page_again.column_chunks, page.column_chunks);
        assert_eq!(shared_page_again.schema_generation, page.schema_generation);
        assert_eq!(shared_page_again.columns, page.columns);
        assert_eq!(shared_page_again.effective_sort, page.effective_sort);

        assert_eq!(cache.restore_shared(&plain_key("tab-missing")), None);

        let half_payload = TABLE_SESSION_CACHE_MAX_BYTES / 2 - 4096;
        let mut cache = TableSessionCache::default();
        let key_a = plain_key("tab-a");
        let key_b = plain_key("tab-b");
        let key_c = plain_key("tab-c");
        let input = bare_browse_input(0);
        cache.insert(
            key_a.clone(),
            input.clone(),
            Arc::new(text_chunk_page(1, half_payload)),
        );
        cache.insert(
            key_b.clone(),
            input.clone(),
            Arc::new(text_chunk_page(2, half_payload)),
        );

        assert!(cache.restore_shared(&key_b).is_some());

        cache.insert(
            key_c.clone(),
            input.clone(),
            Arc::new(text_chunk_page(3, half_payload)),
        );
        assert_eq!(
            cache.probe(&key_a, &input),
            None,
            "least-recently-used entry must be evicted first"
        );
        assert_eq!(cache.probe(&key_b, &input), Some(2));
        assert_eq!(cache.probe(&key_c, &input), Some(3));
    }

    #[test]
    fn bitmap_heavy_pages_evict_lru_first_under_full_bitmap_accounting() {
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let base = estimate_table_session_bytes(&key, &input, &tiny_page(1));
        let bitmaps = bitmap_heavy_page(1, 4, 1_024);
        let grown = estimate_table_session_bytes(&key, &input, &bitmaps);
        assert_eq!(grown - base, 4 * 2 * 1_024 - 40);

        let half_bitmap = (TABLE_SESSION_CACHE_MAX_BYTES / 2 - 4096) / 8;
        let mut cache = TableSessionCache::default();
        let key_a = plain_key("tab-a");
        let key_b = plain_key("tab-b");
        let key_c = plain_key("tab-c");
        let page_a = bitmap_heavy_page(1, 4, half_bitmap);
        let page_b = bitmap_heavy_page(2, 4, half_bitmap);
        let page_c = bitmap_heavy_page(3, 4, half_bitmap);
        for (key, page) in [&key_a, &key_b].iter().zip([&page_a, &page_b]) {
            cache.insert((*key).clone(), input.clone(), Arc::new((*page).clone()));
        }
        assert_eq!(cache.probe(&key_a, &input), Some(1));
        assert_eq!(cache.probe(&key_b, &input), Some(2));

        assert!(cache.restore_shared(&key_b).is_some());

        let evictions = cache.insert(key_c.clone(), input.clone(), Arc::new(page_c.clone()));
        assert_eq!(evictions, 1);
        assert_eq!(
            cache.probe(&key_a, &input),
            None,
            "least-recently-used entry must be evicted first"
        );
        assert_eq!(cache.probe(&key_b, &input), Some(2));
        assert_eq!(cache.probe(&key_c, &input), Some(3));
        let expected = estimate_table_session_bytes(&key_b, &input, &page_b)
            + estimate_table_session_bytes(&key_c, &input, &page_c);
        assert_eq!(cache.stored_bytes, expected);
    }

    #[test]
    fn bitmap_heavy_oversized_entry_is_refused_without_evicting_others() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(1)));
        let stored_before = cache.stored_bytes;

        let oversized = bitmap_heavy_page(9, 4, TABLE_SESSION_CACHE_MAX_BYTES / 4);
        assert!(
            estimate_table_session_bytes(&plain_key("tab-z"), &input, &oversized)
                > TABLE_SESSION_CACHE_MAX_BYTES
        );
        assert_eq!(
            cache.insert(plain_key("tab-z"), input.clone(), Arc::new(oversized)),
            0
        );

        assert_eq!(cache.probe(&plain_key("tab-z"), &input), None);
        assert_eq!(cache.probe(&key, &input), Some(1));
        assert_eq!(cache.stored_bytes, stored_before);
    }

    #[test]
    fn shared_page_lowering_covers_shared_and_owned_pages_for_match_and_mismatch() {
        let full = rich_columns_page(11);

        let cached = Arc::new(full.clone());
        let held = Arc::clone(&cached);
        let lowered = crate::shared_page_for_known_schema(Arc::clone(&cached), Some(11));
        assert_eq!(lowered.columns, None);
        assert_non_column_fields_unchanged(&lowered, &full);
        assert_eq!(held.columns, full.columns, "cache copy stays intact");

        let kept = crate::shared_page_for_known_schema(Arc::clone(&cached), Some(12));
        assert_eq!(kept, full);

        let owned = Arc::new(full.clone());
        assert_eq!(Arc::strong_count(&owned), 1);
        let lowered_owned = crate::shared_page_for_known_schema(owned, Some(11));
        assert_eq!(lowered_owned.columns, None);
        assert_non_column_fields_unchanged(&lowered_owned, &full);

        let owned = Arc::new(full.clone());
        let kept_owned = crate::shared_page_for_known_schema(owned, Some(12));
        assert_eq!(kept_owned, full);

        let cached = Arc::new(full.clone());
        let _held = Arc::clone(&cached);
        let kept_unknown = crate::shared_page_for_known_schema(cached, None);
        assert_eq!(kept_unknown, full);
    }

    #[test]
    fn session_probe_returns_generation_for_byte_identical_request() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let mut input = bare_browse_input(25);
        input.sort = Some(TableSortInput {
            column: "id".to_owned(),
            direction: TableSortDirection::Descending,
        });
        cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(41)));

        assert_eq!(cache.probe(&key, &input), Some(41));
    }

    #[test]
    fn session_probe_misses_when_any_browse_control_differs() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let base = TableBrowseInput {
            offset: 25,
            page_size: BrowsePageSize::Fifty,
            sort: Some(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Ascending,
            }),
            filters: vec![TableFilterInput {
                column: "status".to_owned(),
                operator: TableFilterOperator::Equal,
                value: Some("open".to_owned()),
                second_value: None,
            }],
            default_sort: Some(TableSortInput {
                column: "created_at".to_owned(),
                direction: TableSortDirection::Descending,
            }),
        };
        cache.insert(key.clone(), base.clone(), Arc::new(tiny_page(7)));

        let mut variants = Vec::new();
        let mut variant = base.clone();
        variant.offset += 1;
        variants.push(variant);
        let mut variant = base.clone();
        variant.page_size = BrowsePageSize::OneHundred;
        variants.push(variant);
        let mut variant = base.clone();
        variant.sort = None;
        variants.push(variant);
        let mut variant = base.clone();
        variant.sort = Some(TableSortInput {
            column: "name".to_owned(),
            direction: TableSortDirection::Ascending,
        });
        variants.push(variant);
        let mut variant = base.clone();
        variant.sort = Some(TableSortInput {
            column: "id".to_owned(),
            direction: TableSortDirection::Descending,
        });
        variants.push(variant);
        let mut variant = base.clone();
        variant.filters.clear();
        variants.push(variant);
        let mut variant = base.clone();
        variant.filters[0].column = "email".to_owned();
        variants.push(variant);
        let mut variant = base.clone();
        variant.filters[0].operator = TableFilterOperator::NotEqual;
        variants.push(variant);
        let mut variant = base.clone();
        variant.filters[0].value = None;
        variants.push(variant);
        let mut variant = base.clone();
        variant.filters[0].value = Some("closed".to_owned());
        variants.push(variant);
        let mut variant = base.clone();
        variant.default_sort = None;
        variants.push(variant);
        let mut variant = base.clone();
        variant.default_sort = Some(TableSortInput {
            column: "updated_at".to_owned(),
            direction: TableSortDirection::Descending,
        });
        variants.push(variant);
        let mut variant = base.clone();
        variant.default_sort = Some(TableSortInput {
            column: "created_at".to_owned(),
            direction: TableSortDirection::Ascending,
        });
        variants.push(variant);

        for (index, probe_input) in variants.iter().enumerate() {
            assert_eq!(
                cache.probe(&key, probe_input),
                None,
                "variant {index} must miss the cached entry"
            );
        }
        assert_eq!(cache.probe(&key, &base), Some(7));
        assert_eq!(cache.probe(&plain_key("tab-z"), &base), None);
    }

    #[test]
    fn matching_page_requires_identical_request_and_keeps_entry_on_miss() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(3)));

        assert_eq!(cache.matching_page(&key, &bare_browse_input(999)), None);
        assert_eq!(cache.probe(&key, &input), Some(3));
        assert_eq!(cache.restore(&plain_key("tab-z")), None);
    }

    #[test]
    fn restore_hit_refreshes_recency_so_restored_entry_survives_eviction() {
        let half_payload = TABLE_SESSION_CACHE_MAX_BYTES / 2 - 4096;
        let mut cache = TableSessionCache::default();
        let key_a = plain_key("tab-a");
        let key_b = plain_key("tab-b");
        let key_c = plain_key("tab-c");
        let input = bare_browse_input(0);
        let page_a = text_chunk_page(1, half_payload);
        let page_b = text_chunk_page(2, half_payload);
        let page_c = text_chunk_page(3, half_payload);

        cache.insert(key_a.clone(), input.clone(), Arc::new(page_a.clone()));
        cache.insert(key_b.clone(), input.clone(), Arc::new(page_b.clone()));
        assert_eq!(cache.probe(&key_a, &input), Some(1));
        assert_eq!(cache.probe(&key_b, &input), Some(2));

        assert!(cache.restore(&key_b).is_some());

        cache.insert(key_c.clone(), input.clone(), Arc::new(page_c.clone()));
        assert_eq!(
            cache.probe(&key_a, &input),
            None,
            "least-recently-used entry must be evicted first"
        );
        assert_eq!(cache.probe(&key_b, &input), Some(2));
        assert_eq!(cache.probe(&key_c, &input), Some(3));
        let expected = estimate_table_session_bytes(&key_b, &input, &page_b)
            + estimate_table_session_bytes(&key_c, &input, &page_c);
        assert_eq!(cache.stored_bytes, expected);
    }

    #[test]
    fn matching_page_hit_refreshes_recency_so_hit_entry_survives_eviction() {
        let half_payload = TABLE_SESSION_CACHE_MAX_BYTES / 2 - 4096;
        let mut cache = TableSessionCache::default();
        let key_a = plain_key("tab-a");
        let key_b = plain_key("tab-b");
        let key_c = plain_key("tab-c");
        let input = bare_browse_input(0);

        cache.insert(
            key_a.clone(),
            input.clone(),
            Arc::new(text_chunk_page(1, half_payload)),
        );
        cache.insert(
            key_b.clone(),
            input.clone(),
            Arc::new(text_chunk_page(2, half_payload)),
        );
        assert_eq!(cache.probe(&key_a, &input), Some(1));
        assert_eq!(cache.probe(&key_b, &input), Some(2));

        assert!(cache.matching_page(&key_a, &input).is_some());

        cache.insert(
            key_c.clone(),
            input.clone(),
            Arc::new(text_chunk_page(3, half_payload)),
        );
        assert_eq!(
            cache.probe(&key_a, &input),
            Some(1),
            "recently matched entry must survive"
        );
        assert_eq!(cache.probe(&key_b, &input), None);
        assert_eq!(cache.probe(&key_c, &input), Some(3));
    }

    #[test]
    fn oversized_session_entry_is_refused_without_evicting_others() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let small = tiny_page(1);
        cache.insert(key.clone(), input.clone(), Arc::new(small));
        let stored_before = cache.stored_bytes;

        let oversized = text_chunk_page(9, TABLE_SESSION_CACHE_MAX_BYTES);
        cache.insert(plain_key("tab-z"), input.clone(), Arc::new(oversized));

        assert_eq!(cache.probe(&plain_key("tab-z"), &input), None);
        assert_eq!(cache.probe(&key, &input), Some(1));
        assert_eq!(cache.stored_bytes, stored_before);
    }

    #[test]
    fn reinserting_same_session_key_replaces_stored_bytes_and_page() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let first = text_chunk_page(1, 1000);
        let second = text_chunk_page(2, 2000);

        cache.insert(key.clone(), input.clone(), Arc::new(first));
        let expected = estimate_table_session_bytes(&key, &input, &second);
        cache.insert(key.clone(), input.clone(), Arc::new(second.clone()));

        assert_eq!(cache.matching_page(&key, &input).as_deref(), Some(&second));
        assert_eq!(
            cache
                .restore(&key)
                .map(|record| record.page.schema_generation),
            Some(2)
        );
        assert_eq!(cache.stored_bytes, expected);
    }

    #[test]
    fn removing_session_clears_only_that_tab_namespace() {
        let mut cache = TableSessionCache::default();
        let kept = plain_key("tab-b");
        let removed_orders = plain_key("tab-a");
        let removed_other_table = session_key_parts("tab-a", "profile", "tenant_a", "customers");
        let removed_other_profile = session_key_parts("tab-a", "profile-b", "tenant_a", "orders");
        let input = bare_browse_input(0);
        for (key, generation) in [
            (&kept, 1_u64),
            (&removed_orders, 2),
            (&removed_other_table, 3),
            (&removed_other_profile, 4),
        ] {
            cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(generation)));
        }

        cache.remove_session("tab-a");

        assert_eq!(cache.probe(&kept, &input), Some(1));
        for key in [
            &removed_orders,
            &removed_other_table,
            &removed_other_profile,
        ] {
            assert_eq!(cache.probe(key, &input), None);
            assert_eq!(cache.restore(key), None);
        }
    }

    #[test]
    fn remove_tables_clears_only_named_tables_across_sessions() {
        let mut cache = TableSessionCache::default();
        let orders_a = session_key_parts("tab-a", "p1", "tenant_a", "orders");
        let orders_b = session_key_parts("tab-b", "p1", "tenant_a", "orders");
        let customers = session_key_parts("tab-c", "p1", "tenant_a", "customers");
        let other_database = session_key_parts("tab-d", "p1", "tenant_b", "orders");
        let other_profile = session_key_parts("tab-e", "p2", "tenant_a", "orders");
        let input = bare_browse_input(0);
        for (generation, key) in [
            (1_u64, &orders_a),
            (2, &orders_b),
            (3, &customers),
            (4, &other_database),
            (5, &other_profile),
        ] {
            cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(generation)));
        }

        cache.remove_tables("p1", "tenant_a", &["orders".to_owned()]);

        assert_eq!(cache.probe(&orders_a, &input), None);
        assert_eq!(cache.probe(&orders_b, &input), None);
        for (generation, key) in [(3, &customers), (4, &other_database), (5, &other_profile)] {
            assert_eq!(cache.probe(key, &input), Some(generation));
        }

        cache.remove_tables("p1", "tenant_a", &["customers".to_owned()]);
        assert_eq!(cache.probe(&customers, &input), None);
        assert_eq!(cache.probe(&other_database, &input), Some(4));
    }

    #[test]
    fn write_invalidation_only_narrows_for_certain_single_table_dml() {
        for sql in [
            "SELECT * FROM orders",
            "UPDATE orders SET note = 'x'; DROP TABLE customers",
            ";;;",
        ] {
            assert_eq!(
                plan_write_invalidation(sql),
                WriteInvalidation::NotAWrite,
                "{sql}"
            );
        }
        for (sql, table) in [
            ("UPDATE orders SET note = 'x'", "orders"),
            ("INSERT INTO customers (id) VALUES (1)", "customers"),
            ("DELETE FROM orders WHERE id = 1", "orders"),
        ] {
            assert_eq!(
                plan_write_invalidation(sql),
                WriteInvalidation::Tables(vec![table.to_owned()]),
                "{sql}"
            );
        }
        // A wrong single-table guess here would retain a stale grid, so every
        // uncertain shape must keep the whole-database invalidation path.
        for sql in [
            "ALTER TABLE orders ADD COLUMN c INT",
            "CREATE TABLE orders (id INT)",
            "UPDATE orders JOIN customers SET orders.note = 'x'",
            "DELETE t1 FROM orders t1 JOIN customers t2",
            "WITH c AS (SELECT 1) DELETE FROM orders",
            "UPDATE db.orders SET note = 'x'",
            "EXPLAIN ANALYZE UPDATE orders SET note = 'x'",
        ] {
            assert_eq!(
                plan_write_invalidation(sql),
                WriteInvalidation::WholeDatabase,
                "{sql}"
            );
        }
    }

    #[test]
    fn failed_statement_metadata_plan_only_targets_ddl() {
        // Failed DDL with a provable single target invalidates only that table.
        for (sql, table) in [
            ("ALTER TABLE orders ADD COLUMN c INT", "orders"),
            ("CREATE TABLE orders (id INT)", "orders"),
            ("DROP TABLE IF EXISTS orders", "orders"),
            ("TRUNCATE TABLE orders", "orders"),
        ] {
            assert_eq!(
                plan_failed_statement_metadata_invalidation(sql),
                WriteInvalidation::Tables(vec![table.to_owned()]),
                "{sql}"
            );
        }
        // Unknown DDL targets fall back to whole-database metadata.
        for sql in [
            "CREATE VIEW v AS SELECT 1",
            "DROP INDEX idx ON orders",
            "RENAME TABLE orders TO orders_v2",
        ] {
            assert_eq!(
                plan_failed_statement_metadata_invalidation(sql),
                WriteInvalidation::WholeDatabase,
                "{sql}"
            );
        }
        // The console runs each statement on a pooled connection with a
        // per-run token; no session is pinned across statements. COMMIT and
        // ROLLBACK therefore cannot touch a pending transaction and are no-ops
        // on the failed path. Reads and DML never invalidate metadata either.
        for sql in [
            "COMMIT",
            "ROLLBACK",
            "commit;",
            "ROLLBACK WORK",
            "START TRANSACTION",
            "SELECT * FROM orders",
            "UPDATE orders SET note = 'x'",
            "INSERT INTO orders VALUES (1)",
            // Executable comments are stripped before classification, so they
            // never reach the write path at all.
            "/*!80000 ALTER TABLE orders ADD COLUMN c INT */",
            ";;;",
        ] {
            assert_eq!(
                plan_failed_statement_metadata_invalidation(sql),
                WriteInvalidation::NotAWrite,
                "{sql}"
            );
        }
    }

    struct FailedDdlFixture {
        _directory: tempfile::TempDir,
        engine: Arc<ExplorerEngine>,
        profile_id: String,
        orders_key: (String, String, String),
        customers_key: (String, String, String),
        retained: TableSessionKey,
        retained_input: TableBrowseInput,
    }

    fn failed_ddl_fixture() -> FailedDdlFixture {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine.save_profile(input("")).expect("profile saves");
        let columns = fixture_columns();
        for table in ["orders", "customers"] {
            engine
                .write_cached_schema(&profile.id, "tenant_a", table, &columns, None, &[])
                .expect("cache write should succeed");
        }
        let orders_key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let customers_key = (
            profile.id.clone(),
            "tenant_a".to_owned(),
            "customers".to_owned(),
        );
        for key in [&orders_key, &customers_key] {
            assert!(engine
                .cached_columns(key, &profile.id, "tenant_a", &key.2)
                .expect("read should succeed")
                .is_some());
        }

        let retained = session_key_parts("tab-1", &profile.id, "tenant_a", "orders");
        let retained_input = bare_browse_input(0);
        engine
            .table_sessions
            .lock()
            .expect("sessions should unlock")
            .insert(
                retained.clone(),
                retained_input.clone(),
                Arc::new(tiny_page(7)),
            );
        engine
            .write_cached_table_catalog(
                &profile.id,
                "tenant_a",
                &["orders".to_owned(), "customers".to_owned()],
                false,
            )
            .expect("catalog write should succeed");

        FailedDdlFixture {
            _directory: directory,
            engine,
            profile_id: profile.id,
            orders_key,
            customers_key,
            retained,
            retained_input,
        }
    }

    #[test]
    fn failed_ddl_known_table_drops_only_its_metadata_memo() {
        let fixture = failed_ddl_fixture();
        fixture
            .engine
            .invalidate_failed_ddl_metadata(
                &fixture.profile_id,
                "tenant_a",
                &WriteInvalidation::Tables(vec!["orders".to_owned()]),
            )
            .expect("metadata invalidation should succeed");

        assert!(!fixture
            .engine
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&fixture.orders_key));
        assert!(fixture
            .engine
            .schema_memo
            .lock()
            .unwrap()
            .entries
            .contains_key(&fixture.customers_key));
        assert_eq!(
            fixture
                .engine
                .cached_table_catalog(&fixture.profile_id, "tenant_a")
                .expect("catalog read should succeed"),
            None
        );
        assert_eq!(
            fixture
                .engine
                .table_sessions
                .lock()
                .unwrap()
                .probe(&fixture.retained, &fixture.retained_input),
            Some(7),
            "retained page snapshot must survive failed DDL"
        );
    }

    #[test]
    fn failed_ddl_unknown_tables_drops_all_metadata_but_keeps_snapshots() {
        let fixture = failed_ddl_fixture();
        fixture
            .engine
            .invalidate_failed_ddl_metadata(
                &fixture.profile_id,
                "tenant_a",
                &WriteInvalidation::WholeDatabase,
            )
            .expect("metadata invalidation should succeed");

        for key in [&fixture.orders_key, &fixture.customers_key] {
            assert!(!fixture
                .engine
                .schema_memo
                .lock()
                .unwrap()
                .entries
                .contains_key(key));
        }
        assert_eq!(
            fixture
                .engine
                .cached_table_catalog(&fixture.profile_id, "tenant_a")
                .expect("catalog read should succeed"),
            None
        );
        assert_eq!(
            fixture
                .engine
                .table_sessions
                .lock()
                .unwrap()
                .probe(&fixture.retained, &fixture.retained_input),
            Some(7),
            "retained page snapshot must survive whole-database metadata invalidation"
        );
    }

    #[test]
    fn reconnect_profile_bumps_epoch_drops_pool_and_rebuilds() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");
        engine
            .explorer_for_profile(&profile.id)
            .expect("d1 explorer builds without network");
        let before = engine.pool_epoch.load(Ordering::Acquire);

        engine
            .reconnect_profile(profile.id.clone())
            .expect("reconnect rebuilds the current profile");

        assert_eq!(engine.pool_epoch.load(Ordering::Acquire), before + 1);
        let epoch = engine.pool_epoch.load(Ordering::Acquire);
        assert!(engine
            .explorers
            .lock()
            .expect("pool lock")
            .get(&profile.id, epoch)
            .is_some());
    }

    #[test]
    fn failed_reconnect_bumps_epoch_and_leaves_no_cached_pool() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");
        engine
            .explorer_for_profile(&profile.id)
            .expect("d1 explorer builds without network");
        let epoch = engine.pool_epoch.load(Ordering::Acquire);
        let explorer = engine
            .explorers
            .lock()
            .expect("pool lock")
            .get(&profile.id, epoch)
            .expect("pool is cached");
        engine.explorers.lock().expect("pool lock").publish(
            "missing".to_owned(),
            explorer,
            epoch,
            epoch,
        );

        let error = engine
            .reconnect_profile("missing".to_owned())
            .expect_err("unknown profile cannot reconnect");
        assert!(matches!(error, ExplorerError::ProfileNotFound));
        let new_epoch = engine.pool_epoch.load(Ordering::Acquire);
        assert_eq!(new_epoch, epoch + 1);
        assert!(engine
            .explorers
            .lock()
            .expect("pool lock")
            .get("missing", new_epoch)
            .is_none());
    }

    #[test]
    fn cancel_mysql_query_rejects_out_of_range_ids_and_non_mysql_profiles() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        for id in [0_u64, u64::from(u32::MAX) + 1, u64::MAX] {
            assert!(
                matches!(
                    engine.cancel_mysql_query(mysql.id.clone(), id),
                    Err(ExplorerError::InvalidQuery)
                ),
                "id {id} must be rejected before any connection is opened"
            );
        }
        let d1 = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");
        assert!(matches!(
            engine.cancel_mysql_query(d1.id, 42),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn mysql_connection_id_rejects_d1_profiles() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let d1 = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");
        engine
            .explorer_for_profile(&d1.id)
            .expect("d1 explorer builds without network");
        assert!(matches!(
            engine.mysql_connection_id(d1.id),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn mysql_connection_id_requires_a_prior_query_and_opens_no_pool() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");

        // No ad-hoc query has run, so there is no captured id. The call must
        // reject without trying to open a pool (the test host has no MySQL).
        assert!(matches!(
            engine.mysql_connection_id(mysql.id.clone()),
            Err(ExplorerError::InvalidQuery)
        ));
        let epoch = engine.pool_epoch.load(Ordering::Acquire);
        assert!(engine
            .explorers
            .lock()
            .expect("pool lock")
            .get(&mysql.id, epoch)
            .is_none());

        assert!(matches!(
            engine.mysql_connection_id("does-not-exist".to_owned()),
            Err(ExplorerError::ProfileNotFound)
        ));
    }

    #[test]
    fn run_token_mapping_survives_a_later_query_overwriting_the_legacy_id() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");

        // Run A starts and captures connection 100; a later run B (e.g. a
        // different tab, or an EXPLAIN that also ran a query) captures 200.
        let (slot_a, guard_a) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("run A registers");
        let (slot_b, guard_b) = engine
            .register_query_run_connection_id(&mysql.id, 42)
            .expect("run B registers");
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id.clone(), 41),
            Err(ExplorerError::InvalidQuery)
        ));
        *slot_a.lock().expect("slot lock") = Some(100);
        *slot_b.lock().expect("slot lock") = Some(200);
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 41)
                .expect("A keeps its own id"),
            100
        );
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 42)
                .expect("B has its own id"),
            200
        );

        // A completes; its id is removed without disturbing the still-running B.
        drop(guard_a);
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id.clone(), 41),
            Err(ExplorerError::InvalidQuery)
        ));
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 42)
                .expect("B is unaffected by A's completion"),
            200
        );
        drop(guard_b);
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id.clone(), 42),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn run_token_mapping_is_scoped_to_profile_and_rejects_d1() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        let d1 = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");
        let (slot, _guard) = engine
            .register_query_run_connection_id(&mysql.id, 7)
            .expect("register");
        *slot.lock().expect("slot lock") = Some(55);

        assert!(matches!(
            engine.mysql_connection_id_for_run(d1.id, 7),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id.clone(), 8),
            Err(ExplorerError::InvalidQuery)
        ));
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id, 7)
                .expect("same profile and token resolves"),
            55
        );
    }

    #[test]
    fn run_token_mapping_is_bounded() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        for token in 0..(super::MAX_TRACKED_QUERY_RUNS as u64 + 5) {
            let (_slot, guard) = engine
                .register_query_run_connection_id("profile-a", token)
                .expect("register");
            std::mem::forget(guard);
        }
        let retained = engine
            .query_run_connection_ids
            .lock()
            .expect("map lock")
            .len();
        assert!(retained <= super::MAX_TRACKED_QUERY_RUNS);
    }

    #[test]
    fn capacity_does_not_cancel_live_runs_or_let_stale_guards_remove_new_slots() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        let capacity = super::MAX_TRACKED_QUERY_RUNS as u64;

        let (first_slot, first_guard) = engine
            .register_query_run_connection_id(&mysql.id, 0)
            .expect("first run registers");
        *first_slot.lock().expect("slot lock") = Some(100);

        for token in 1..=capacity {
            let (_slot, guard) = engine
                .register_query_run_connection_id(&mysql.id, token)
                .expect("later run registers");
            std::mem::forget(guard);
        }
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 0)
                .expect("first run keeps its Stop registration"),
            100
        );
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id.clone(), capacity),
            Err(ExplorerError::InvalidQuery)
        ));

        // A stale guard must not remove a newer slot registered under the same
        // profile/token identity.
        let (new_slot, new_guard) = engine
            .register_query_run_connection_id(&mysql.id, 7)
            .expect("re-registration replaces the slot");
        *new_slot.lock().expect("slot lock") = Some(777);
        drop(first_guard);
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 7)
                .expect("new slot survives an unrelated stale guard drop"),
            777
        );
        drop(new_guard);
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id, 7),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn stale_guard_does_not_remove_a_reregistered_slot() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");

        let (old_slot, old_guard) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("old registration");
        *old_slot.lock().expect("slot lock") = Some(111);
        let (new_slot, new_guard) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("re-registration");
        *new_slot.lock().expect("slot lock") = Some(222);

        drop(old_guard);
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 41)
                .expect("new slot must survive the old guard"),
            222
        );
        drop(new_guard);
        assert!(matches!(
            engine.mysql_connection_id_for_run(mysql.id, 41),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn cancel_for_run_never_kills_a_stale_id_after_the_run_completed() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        let (slot, guard) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("register");
        *slot.lock().expect("slot lock") = Some(100);
        let config = match engine.profile_target(&mysql.id).expect("target") {
            ProfileTarget::MySql(config) => config,
            ProfileTarget::D1 { .. } => panic!("mysql profile expected"),
        };

        // The caller resolves id 100 for this run, then the run completes and
        // the guard removes the mapping before the KILL can be sent.
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 41)
                .expect("id resolved before completion"),
            100
        );
        drop(guard);

        // The combined call must not send KILL for the recycled connection id.
        assert_eq!(
            engine
                .cancel_mysql_query_for_run(mysql.id.clone(), 41)
                .expect("no kill is attempted for a finished run"),
            MysqlCancelOutcome::AlreadyFinished
        );
        assert_eq!(
            engine
                .cancel_mysql_query_for_resolved_run(&mysql.id, 41, &config, &slot, 100)
                .expect("re-verification rejects the previously resolved slot"),
            MysqlCancelOutcome::AlreadyFinished
        );
    }

    #[test]
    fn cancel_for_run_rejects_a_replaced_slot_when_the_id_is_reused() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        let config = match engine.profile_target(&mysql.id).expect("target") {
            ProfileTarget::MySql(config) => config,
            ProfileTarget::D1 { .. } => panic!("mysql profile expected"),
        };

        // Run A resolves id 100. A later run reuses the same token and captures
        // id 200, so a KILL for the old slot would hit unrelated work.
        let (slot_a, guard_a) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("run A registers");
        *slot_a.lock().expect("slot lock") = Some(100);
        let (slot_b, guard_b) = engine
            .register_query_run_connection_id(&mysql.id, 41)
            .expect("run B re-registers");
        *slot_b.lock().expect("slot lock") = Some(200);

        assert_eq!(
            engine
                .cancel_mysql_query_for_resolved_run(&mysql.id, 41, &config, &slot_a, 100)
                .expect("old slot is no longer the run's mapping"),
            MysqlCancelOutcome::AlreadyFinished
        );
        assert_eq!(
            engine
                .mysql_connection_id_for_run(mysql.id.clone(), 41)
                .expect("the newer run keeps its own id"),
            200
        );
        drop(guard_a);
        drop(guard_b);
    }

    #[test]
    fn cancel_for_run_rejects_d1_and_unknown_tokens() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let mysql = engine.save_profile(input("")).expect("mysql profile saves");
        let d1 = engine
            .save_profile(d1_input(Some("shop1")))
            .expect("d1 profile saves");

        assert!(matches!(
            engine.cancel_mysql_query_for_run(d1.id, 41),
            Err(ExplorerError::InvalidQuery)
        ));
        assert_eq!(
            engine
                .cancel_mysql_query_for_run(mysql.id, 41)
                .expect("no in-flight run"),
            MysqlCancelOutcome::AlreadyFinished
        );
    }

    #[test]
    fn removing_table_clears_it_across_sessions_but_keeps_other_tables_and_profiles() {
        let mut cache = TableSessionCache::default();
        let orders_tab_a = session_key_parts("tab-a", "p1", "tenant_a", "orders");
        let orders_tab_b = session_key_parts("tab-b", "p1", "tenant_a", "orders");
        let customers = session_key_parts("tab-c", "p1", "tenant_a", "customers");
        let other_database = session_key_parts("tab-d", "p1", "tenant_b", "orders");
        let other_profile = session_key_parts("tab-e", "p2", "tenant_a", "orders");
        let input = bare_browse_input(0);
        for (generation, key) in [
            (1_u64, &orders_tab_a),
            (2, &orders_tab_b),
            (3, &customers),
            (4, &other_database),
            (5, &other_profile),
        ] {
            cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(generation)));
        }

        cache.remove_table("p1", "tenant_a", "orders");

        for key in [&orders_tab_a, &orders_tab_b] {
            assert_eq!(cache.probe(key, &input), None);
        }
        for (generation, key) in [(3, &customers), (4, &other_database), (5, &other_profile)] {
            assert_eq!(cache.probe(key, &input), Some(generation));
        }
    }

    #[test]
    fn removing_profile_clears_everything_for_it_but_leaves_other_profiles() {
        let mut cache = TableSessionCache::default();
        let kept_orders = session_key_parts("tab-x", "p2", "tenant_a", "orders");
        let kept_customers = session_key_parts("tab-y", "p2", "tenant_a", "customers");
        let removed_one = session_key_parts("tab-a", "p1", "tenant_a", "orders");
        let removed_two = session_key_parts("tab-b", "p1", "tenant_b", "customers");
        let input = bare_browse_input(0);
        for (generation, key) in [
            (1_u64, &kept_orders),
            (2, &kept_customers),
            (3, &removed_one),
            (4, &removed_two),
        ] {
            cache.insert(key.clone(), input.clone(), Arc::new(tiny_page(generation)));
        }

        cache.remove_profile("p1");

        assert_eq!(cache.probe(&kept_orders, &input), Some(1));
        assert_eq!(cache.probe(&kept_customers, &input), Some(2));
        for key in [&removed_one, &removed_two] {
            assert_eq!(cache.probe(key, &input), None);
        }
    }

    #[test]
    fn table_session_estimate_is_deterministic_and_monotonic_in_content() {
        let key = plain_key("tab-a");
        let input = bare_browse_input(0);
        let small = tiny_page(1);

        let baseline = estimate_table_session_bytes(&key, &input, &small);
        assert!(baseline >= 1024);
        assert_eq!(
            baseline,
            estimate_table_session_bytes(&key, &input, &tiny_page(1))
        );

        let longer_payload = text_chunk_page(1, 512);
        assert!(
            estimate_table_session_bytes(&key, &input, &longer_payload) > baseline,
            "longer stored values must raise the estimate"
        );

        let mut filtered_input = bare_browse_input(0);
        filtered_input.filters = vec![TableFilterInput {
            column: "status".to_owned(),
            operator: TableFilterOperator::Equal,
            value: Some("open".to_owned()),
            second_value: None,
        }];
        assert!(
            estimate_table_session_bytes(&key, &filtered_input, &small) > baseline,
            "extra filters must raise the estimate"
        );

        let longer_key = session_key_parts("tab-a", "profile", "tenant_a", "very_long_table_name");
        assert!(
            estimate_table_session_bytes(&longer_key, &input, &small) > baseline,
            "longer key names must raise the estimate"
        );

        let mut with_columns = tiny_page(1);
        with_columns.columns = Some(fixture_columns().into_iter().map(column_record).collect());
        assert!(
            estimate_table_session_bytes(&key, &input, &with_columns) > baseline,
            "column metadata must raise the estimate"
        );
    }

    #[test]
    fn realistic_browse_page_estimates_far_below_cache_budget() {
        use my_dbms_connectors::TableCellValue as V;

        let rows: Vec<Vec<V>> = (0..25)
            .map(|row| {
                (0..5)
                    .map(|column| V::Text {
                        value: format!("value-{column}-for-row-{row}"),
                        truncated: false,
                    })
                    .collect()
            })
            .collect();
        let row_count = rows.len();
        let page = TablePageRecord {
            columns: Some(fixture_columns().into_iter().map(column_record).collect()),
            column_chunks: column_chunks(rows),
            offset: 0,
            page_size: 50,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count: u32::try_from(row_count).expect("row count fits u32"),
            column_count: 5,
            schema_generation: 1,
            effective_sort: None,
        };

        let estimate =
            estimate_table_session_bytes(&plain_key("tab-a"), &bare_browse_input(0), &page);

        assert!(estimate > 1024);
        assert!(
            estimate < TABLE_SESSION_CACHE_MAX_BYTES / 1024,
            "a realistic page ({estimate}) must stay far below the budget"
        );
    }

    #[test]
    fn profile_id_validation_enforces_bounds_and_rejects_nul() {
        assert!(validate_profile_id("profile-a").is_ok());
        assert!(validate_profile_id(&"p".repeat(128)).is_ok());
        assert!(matches!(
            validate_profile_id(""),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_profile_id(&"p".repeat(129)),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_profile_id("profile-\0id"),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn session_id_validation_enforces_bounds_and_rejects_nul() {
        assert!(validate_session_id("tab-1").is_ok());
        assert!(validate_session_id(&"t".repeat(128)).is_ok());
        assert!(matches!(
            validate_session_id(""),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_session_id(&"t".repeat(129)),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_session_id("tab-\0x1"),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn database_name_validation_rejects_empty_oversized_nul_and_untrimmed_names() {
        assert!(validate_database_name("tenant_a").is_ok());
        assert!(validate_database_name(&"d".repeat(64)).is_ok());
        assert!(validate_database_name("tenant a").is_ok());
        assert!(matches!(
            validate_database_name(""),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_database_name(&"d".repeat(65)),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_database_name("tenant\0a"),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_database_name(" tenant_a"),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_database_name("tenant_a "),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_database_name("tenant_a\n"),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn app_setting_validation_enforces_key_and_value_limits() {
        assert!(validate_app_setting("startup.mode", None).is_ok());
        assert!(validate_app_setting("startup.mode", Some("")).is_ok());
        assert!(validate_app_setting(&"k".repeat(MAX_APP_SETTING_KEY_BYTES), None).is_ok());
        assert!(validate_app_setting(
            "startup.mode",
            Some(&"v".repeat(MAX_APP_SETTING_VALUE_BYTES))
        )
        .is_ok());

        assert!(matches!(
            validate_app_setting("", None),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_app_setting(&"k".repeat(MAX_APP_SETTING_KEY_BYTES + 1), None),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_app_setting("start\0up", None),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_app_setting(
                "startup.mode",
                Some(&"v".repeat(MAX_APP_SETTING_VALUE_BYTES + 1))
            ),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            validate_app_setting("startup.mode", Some("val\0ue")),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    #[test]
    fn browse_request_maps_every_page_size_variant() {
        for (ffi_size, domain_size) in [
            (BrowsePageSize::TwentyFive, 25_u32),
            (BrowsePageSize::Fifty, 50),
            (BrowsePageSize::OneHundred, 100),
            (BrowsePageSize::TwoHundred, 200),
        ] {
            let request = browse_request(TableBrowseInput {
                offset: 0,
                page_size: ffi_size,
                sort: None,
                filters: Vec::new(),
                default_sort: None,
            });
            assert_eq!(request.page_size, domain_size);
        }
    }

    #[test]
    fn browse_request_maps_sort_default_sort_and_null_filter_shapes() {
        let request = browse_request(TableBrowseInput {
            offset: 75,
            page_size: BrowsePageSize::TwoHundred,
            sort: Some(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Descending,
            }),
            filters: vec![
                TableFilterInput {
                    column: "deleted_at".to_owned(),
                    operator: TableFilterOperator::IsNull,
                    value: None,
                    second_value: None,
                },
                TableFilterInput {
                    column: "email".to_owned(),
                    operator: TableFilterOperator::Contains,
                    value: Some("example".to_owned()),
                    second_value: None,
                },
            ],
            default_sort: Some(TableSortInput {
                column: "created_at".to_owned(),
                direction: TableSortDirection::Ascending,
            }),
        });

        assert_eq!(request.offset, 75);
        assert_eq!(
            request.sort,
            Some(my_dbms_domain::TableSort {
                column: "id".to_owned(),
                direction: my_dbms_domain::SortDirection::Descending,
            })
        );
        assert_eq!(
            request.default_sort,
            Some(my_dbms_domain::TableSort {
                column: "created_at".to_owned(),
                direction: my_dbms_domain::SortDirection::Ascending,
            })
        );
        assert_eq!(request.filters.len(), 2);
        assert_eq!(request.filters[0].column, "deleted_at");
        assert_eq!(
            request.filters[0].operator,
            my_dbms_domain::FilterOperator::IsNull
        );
        assert_eq!(request.filters[0].value, None);
        assert_eq!(
            request.filters[1].operator,
            my_dbms_domain::FilterOperator::Contains
        );
        assert_eq!(request.filters[1].value, Some("example".to_owned()));

        let empty = browse_request(bare_browse_input(0));
        assert!(empty.sort.is_none());
        assert!(empty.default_sort.is_none());
        assert!(empty.filters.is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn table_filter_operator_maps_every_variant() {
        for (ffi_operator, domain_operator) in [
            (
                TableFilterOperator::Contains,
                my_dbms_domain::FilterOperator::Contains,
            ),
            (
                TableFilterOperator::DoesNotContain,
                my_dbms_domain::FilterOperator::DoesNotContain,
            ),
            (
                TableFilterOperator::StartsWith,
                my_dbms_domain::FilterOperator::StartsWith,
            ),
            (
                TableFilterOperator::DoesNotStartWith,
                my_dbms_domain::FilterOperator::DoesNotStartWith,
            ),
            (
                TableFilterOperator::EndsWith,
                my_dbms_domain::FilterOperator::EndsWith,
            ),
            (
                TableFilterOperator::DoesNotEndWith,
                my_dbms_domain::FilterOperator::DoesNotEndWith,
            ),
            (
                TableFilterOperator::MatchesRegex,
                my_dbms_domain::FilterOperator::MatchesRegex,
            ),
            (
                TableFilterOperator::DoesNotMatchRegex,
                my_dbms_domain::FilterOperator::DoesNotMatchRegex,
            ),
            (
                TableFilterOperator::Equal,
                my_dbms_domain::FilterOperator::Equal,
            ),
            (
                TableFilterOperator::NotEqual,
                my_dbms_domain::FilterOperator::NotEqual,
            ),
            (TableFilterOperator::In, my_dbms_domain::FilterOperator::In),
            (
                TableFilterOperator::NotIn,
                my_dbms_domain::FilterOperator::NotIn,
            ),
            (
                TableFilterOperator::GreaterThan,
                my_dbms_domain::FilterOperator::GreaterThan,
            ),
            (
                TableFilterOperator::GreaterOrEqual,
                my_dbms_domain::FilterOperator::GreaterOrEqual,
            ),
            (
                TableFilterOperator::LessThan,
                my_dbms_domain::FilterOperator::LessThan,
            ),
            (
                TableFilterOperator::LessOrEqual,
                my_dbms_domain::FilterOperator::LessOrEqual,
            ),
            (
                TableFilterOperator::Between,
                my_dbms_domain::FilterOperator::Between,
            ),
            (
                TableFilterOperator::NotBetween,
                my_dbms_domain::FilterOperator::NotBetween,
            ),
            (
                TableFilterOperator::IsEmpty,
                my_dbms_domain::FilterOperator::IsEmpty,
            ),
            (
                TableFilterOperator::IsNotEmpty,
                my_dbms_domain::FilterOperator::IsNotEmpty,
            ),
            (
                TableFilterOperator::IsTrue,
                my_dbms_domain::FilterOperator::IsTrue,
            ),
            (
                TableFilterOperator::IsFalse,
                my_dbms_domain::FilterOperator::IsFalse,
            ),
            (
                TableFilterOperator::JsonContains,
                my_dbms_domain::FilterOperator::JsonContains,
            ),
            (
                TableFilterOperator::JsonDoesNotContain,
                my_dbms_domain::FilterOperator::JsonDoesNotContain,
            ),
            (
                TableFilterOperator::HasJsonPath,
                my_dbms_domain::FilterOperator::HasJsonPath,
            ),
            (
                TableFilterOperator::DoesNotHaveJsonPath,
                my_dbms_domain::FilterOperator::DoesNotHaveJsonPath,
            ),
            (
                TableFilterOperator::IsNull,
                my_dbms_domain::FilterOperator::IsNull,
            ),
            (
                TableFilterOperator::IsNotNull,
                my_dbms_domain::FilterOperator::IsNotNull,
            ),
        ] {
            assert_eq!(table_filter_operator(ffi_operator), domain_operator);
        }
    }

    #[test]
    fn cell_update_request_preserves_target_ordered_keys_and_null_write() {
        let request = cell_update_request(CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![
                PrimaryKeyValueInput {
                    column: "tenant_id".to_owned(),
                    value: "3".to_owned(),
                },
                PrimaryKeyValueInput {
                    column: "id".to_owned(),
                    value: "11".to_owned(),
                },
            ],
            new_value: None,
        });

        assert_eq!(request.target_column, "status");
        assert_eq!(
            request.primary_key_values,
            vec![
                my_dbms_domain::PrimaryKeyValue {
                    column: "tenant_id".to_owned(),
                    value: "3".to_owned(),
                },
                my_dbms_domain::PrimaryKeyValue {
                    column: "id".to_owned(),
                    value: "11".to_owned(),
                },
            ]
        );
        assert_eq!(request.new_value, None);

        let written = cell_update_request(CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![PrimaryKeyValueInput {
                column: "id".to_owned(),
                value: "11".to_owned(),
            }],
            new_value: Some("paid".to_owned()),
        });
        assert_eq!(written.new_value, Some("paid".to_owned()));
    }

    #[test]
    fn cell_read_request_preserves_target_and_ordered_composite_key() {
        let request = cell_read_request(super::CellReadInput {
            target_column: "payload".to_owned(),
            primary_key_values: vec![
                PrimaryKeyValueInput {
                    column: "tenant_id".to_owned(),
                    value: "7".to_owned(),
                },
                PrimaryKeyValueInput {
                    column: "region".to_owned(),
                    value: "eu".to_owned(),
                },
            ],
        });

        assert_eq!(request.target_column, "payload");
        assert_eq!(
            request.primary_key_values,
            vec![
                my_dbms_domain::PrimaryKeyValue {
                    column: "tenant_id".to_owned(),
                    value: "7".to_owned(),
                },
                my_dbms_domain::PrimaryKeyValue {
                    column: "region".to_owned(),
                    value: "eu".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn table_sort_input_maps_both_directions() {
        assert_eq!(
            table_sort_from_input(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Ascending,
            }),
            my_dbms_domain::TableSort {
                column: "id".to_owned(),
                direction: my_dbms_domain::SortDirection::Ascending,
            }
        );
        assert_eq!(
            table_sort_from_input(TableSortInput {
                column: "created_at".to_owned(),
                direction: TableSortDirection::Descending,
            }),
            my_dbms_domain::TableSort {
                column: "created_at".to_owned(),
                direction: my_dbms_domain::SortDirection::Descending,
            }
        );
    }

    #[test]
    fn table_page_record_transfers_every_field_from_connector_page() {
        use my_dbms_connectors::{TableCellValue as V, TableLoadMetrics, TablePage};

        let columns = fixture_columns();
        let expected_generation = table_schema_generation(&columns);
        let rows = vec![
            vec![
                V::SignedInteger(7),
                V::Text {
                    value: "ok".to_owned(),
                    truncated: false,
                },
            ],
            vec![V::SignedInteger(-3), V::Null],
        ];
        let expected_chunks = column_chunks(rows.clone());

        let record = table_page_record(
            TablePage {
                columns,
                rows,
                offset: 75,
                page_size: 25,
                has_more: true,
                metrics: TableLoadMetrics {
                    connection_acquire_ms: 5,
                    metadata_ms: 7,
                    query_decode_ms: 11,
                    metadata_query_count: 0,
                    data_query_count: 0,
                },
                effective_sort: Some(my_dbms_domain::TableSort {
                    column: "id".to_owned(),
                    direction: my_dbms_domain::SortDirection::Descending,
                }),
            },
            true,
            3,
        );

        assert_eq!(record.row_count, 2);
        assert_eq!(record.column_count, 2);
        assert_eq!(record.offset, 75);
        assert_eq!(record.page_size, 25);
        assert!(record.has_more);
        assert!(record.pool_reused);
        assert_eq!(record.connection_acquire_ms, 8);
        assert_eq!(record.metadata_ms, 7);
        assert_eq!(record.query_decode_ms, 11);
        assert_eq!(record.schema_generation, expected_generation);
        assert_eq!(
            record.effective_sort,
            Some(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Descending,
            })
        );
        assert_eq!(
            record.columns,
            Some(fixture_columns().into_iter().map(column_record).collect())
        );
        assert_eq!(record.column_chunks, expected_chunks);
        assert_eq!(expected_chunks[0].int64_values, [7, -3]);
        assert_eq!(expected_chunks[1].null_bitmap, [0b10]);
    }

    #[test]
    fn column_chunks_marks_first_and_last_row_null_edges() {
        use my_dbms_connectors::TableCellValue as V;

        let first_null = column_chunks(vec![
            vec![V::Null],
            vec![V::Text {
                value: "after".to_owned(),
                truncated: false,
            }],
        ]);
        assert_eq!(first_null.len(), 1);
        assert_eq!(first_null[0].kind, ColumnKind::Text);
        assert_eq!(first_null[0].null_bitmap, [0b01]);
        assert_eq!(first_null[0].string_values, ["after"]);

        let last_null = column_chunks(vec![
            vec![V::SignedInteger(1)],
            vec![V::SignedInteger(2)],
            vec![V::Null],
        ]);
        assert_eq!(last_null[0].kind, ColumnKind::SignedInteger);
        assert_eq!(last_null[0].null_bitmap, [0b100]);
        assert_eq!(last_null[0].int64_values, [1, 2]);

        let nine_rows_first_null: Vec<Vec<V>> = (0..9)
            .map(|row| {
                if row == 0 {
                    vec![V::Null]
                } else {
                    vec![V::SignedInteger(i64::from(row))]
                }
            })
            .collect();
        let padded = column_chunks(nine_rows_first_null);
        assert_eq!(padded[0].null_bitmap.len(), 2);
        assert_eq!(padded[0].null_bitmap, [0b0000_0001, 0]);
        assert_eq!(padded[0].int64_values.len(), 8);
    }

    #[test]
    fn column_chunks_handles_all_null_columns_across_bitmap_padding() {
        use my_dbms_connectors::TableCellValue as V;

        let three_rows = column_chunks(vec![vec![V::Null], vec![V::Null], vec![V::Null]]);
        assert_eq!(three_rows.len(), 1);
        assert_eq!(three_rows[0].kind, ColumnKind::Null);
        assert_eq!(three_rows[0].null_bitmap, [0b111]);
        assert!(three_rows[0].int64_values.is_empty());
        assert!(three_rows[0].float64_values.is_empty());
        assert!(three_rows[0].string_values.is_empty());
        assert!(three_rows[0].binary_values.is_empty());
        assert!(three_rows[0].truncated_bitmap.is_empty());

        let nine_rows: Vec<Vec<V>> = vec![vec![V::Null]; 9];
        let padded = column_chunks(nine_rows);
        assert_eq!(padded[0].kind, ColumnKind::Null);
        assert_eq!(padded[0].null_bitmap.len(), 2);
        assert_eq!(padded[0].null_bitmap, [0xff, 0b0000_0001]);

        assert!(column_chunks(Vec::new()).is_empty());
    }

    #[test]
    fn column_chunks_dense_pages_keep_zero_bitmaps_dense_order_and_preserve_unsigned_bits() {
        use my_dbms_connectors::TableCellValue as V;

        let rows: Vec<Vec<V>> = (0..10)
            .map(|row| vec![V::SignedInteger(i64::from(row))])
            .collect();
        let dense = column_chunks(rows);
        assert_eq!(dense[0].kind, ColumnKind::SignedInteger);
        assert_eq!(dense[0].null_bitmap.len(), 2);
        assert_eq!(dense[0].null_bitmap, [0, 0]);
        assert_eq!(
            dense[0].int64_values,
            (0..10).map(i64::from).collect::<Vec<i64>>()
        );

        // Every `u64` must survive the `i64` wire slot bit-for-bit: a clamped
        // value would make a `BIGINT UNSIGNED` primary key address the wrong
        // row on copy, filter, and edit alike.
        for value in [0u64, 1, 15_000, i64::MAX as u64, u64::MAX] {
            let chunk = column_chunks(vec![vec![V::UnsignedInteger(value)]]);
            assert_eq!(chunk[0].kind, ColumnKind::UnsignedInteger);
            assert_eq!(
                super::unsigned_from_wire_bits(chunk[0].int64_values[0]),
                value,
                "unsigned value {value} must round-trip"
            );
        }

        let zero = column_chunks(vec![vec![V::UnsignedInteger(0)]]);
        assert_eq!(zero[0].int64_values, [0]);
    }

    #[test]
    fn schema_generation_changes_detect_every_column_metadata_field() {
        let base = ColumnDescription {
            name: "id".to_owned(),
            data_type: "bigint".to_owned(),
            nullable: false,
            column_key: "PRI".to_owned(),
            is_auto_increment: true,
        };
        let generation = table_schema_generation(std::slice::from_ref(&base));

        let mut renamed = base.clone();
        renamed.name = "identifier".to_owned();
        assert_ne!(table_schema_generation(&[renamed]), generation);

        let mut re_typed = base.clone();
        re_typed.data_type = "int".to_owned();
        assert_ne!(table_schema_generation(&[re_typed]), generation);

        let mut nullable = base.clone();
        nullable.nullable = true;
        assert_ne!(table_schema_generation(&[nullable]), generation);

        let mut unkeyed = base.clone();
        unkeyed.column_key = String::new();
        assert_ne!(table_schema_generation(&[unkeyed]), generation);

        let mut not_auto_increment = base.clone();
        not_auto_increment.is_auto_increment = false;
        assert_ne!(table_schema_generation(&[not_auto_increment]), generation);

        let other = ColumnDescription {
            name: "status".to_owned(),
            data_type: "varchar(32)".to_owned(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        };
        assert_ne!(
            table_schema_generation(&[base.clone(), other.clone()]),
            table_schema_generation(&[other, base])
        );
        assert_ne!(table_schema_generation(&[]), generation);
    }

    #[test]
    fn draft_connection_validates_input_before_any_network_attempt() {
        let mut blank_host = input("");
        blank_host.host.clear();
        assert!(matches!(
            test_draft_connection(blank_host),
            Err(ExplorerError::InvalidProfile)
        ));

        let mut zero_port = input("");
        zero_port.port = 0;
        assert!(matches!(
            test_draft_connection(zero_port),
            Err(ExplorerError::InvalidProfile)
        ));

        let mut blank_name = input("");
        blank_name.name = "   ".to_owned();
        assert!(matches!(
            test_draft_connection(blank_name),
            Err(ExplorerError::InvalidProfile)
        ));

        let mut oversized_folder = input("");
        oversized_folder.folder = Some("f".repeat(129));
        assert!(matches!(
            test_draft_connection(oversized_folder),
            Err(ExplorerError::InvalidProfile)
        ));
    }

    fn browse_input(offset: u64, page_size: BrowsePageSize) -> TableBrowseInput {
        TableBrowseInput {
            offset,
            page_size,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    fn fixture_page(offset: u64) -> TablePageRecord {
        TablePageRecord {
            columns: None,
            column_chunks: Vec::new(),
            offset,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count: 0,
            column_count: 0,
            schema_generation: 7,
            effective_sort: None,
        }
    }

    fn open_usage_engine() -> (tempfile::TempDir, std::sync::Arc<ExplorerEngine>) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("engine should open");
        (directory, engine)
    }

    fn usage_buffer_len(engine: &ExplorerEngine) -> usize {
        engine
            .usage_buffer
            .lock()
            .expect("usage buffer should unlock")
            .len()
    }

    fn usage_row_count(engine: &ExplorerEngine) -> u64 {
        engine
            .store
            .lock()
            .expect("store should unlock")
            .usage_events()
            .row_count()
            .expect("usage rows should count")
    }

    #[test]
    fn usage_offset_buckets_split_first_page_two_and_deeper() {
        assert_eq!(offset_bucket(0, 25), 0);
        assert_eq!(offset_bucket(25, 25), 1);
        assert_eq!(offset_bucket(50, 25), 2);
        assert_eq!(offset_bucket(200, 200), 1);
        assert_eq!(offset_bucket(201, 200), 2);
        assert_eq!(browse_page_size_value(BrowsePageSize::TwentyFive), 25);
        assert_eq!(browse_page_size_value(BrowsePageSize::TwoHundred), 200);
    }

    #[test]
    fn usage_transitions_detect_open_filter_and_sort_commits() {
        let first = browse_input(0, BrowsePageSize::TwentyFive);
        assert_eq!(
            usage_transition_kinds(None, &first),
            vec![UsageEventKind::TableOpen]
        );
        assert!(usage_transition_kinds(Some(&first), &first).is_empty());

        let mut filtered = first.clone();
        filtered.filters.push(TableFilterInput {
            column: "status".to_owned(),
            operator: TableFilterOperator::Equal,
            value: Some("shipped".to_owned()),
            second_value: None,
        });
        assert_eq!(
            usage_transition_kinds(Some(&first), &filtered),
            vec![UsageEventKind::FilterApply]
        );
        assert_eq!(
            usage_transition_kinds(Some(&filtered), &first),
            vec![UsageEventKind::FilterClear]
        );

        let mut sorted = first.clone();
        sorted.sort = Some(TableSortInput {
            column: "time_created".to_owned(),
            direction: TableSortDirection::Descending,
        });
        assert_eq!(
            usage_transition_kinds(Some(&first), &sorted),
            vec![UsageEventKind::SortApply]
        );

        let mut resorted = sorted.clone();
        resorted.sort = Some(TableSortInput {
            column: "time_created".to_owned(),
            direction: TableSortDirection::Ascending,
        });
        assert_eq!(
            usage_transition_kinds(Some(&sorted), &resorted),
            vec![UsageEventKind::SortApply]
        );
    }

    #[test]
    fn usage_filter_summary_keeps_columns_and_operators_without_values() {
        let filters = vec![
            TableFilterInput {
                column: "status".to_owned(),
                operator: TableFilterOperator::Equal,
                value: Some("s3cret-value".to_owned()),
                second_value: None,
            },
            TableFilterInput {
                column: "deleted_at".to_owned(),
                operator: TableFilterOperator::IsNull,
                value: None,
                second_value: None,
            },
        ];
        let summary = filter_summary_json(&filters);
        assert_eq!(
            summary,
            r#"[{"c":"status","o":"Equal","v":true},{"c":"deleted_at","o":"IsNull","v":false}]"#
        );
        assert!(!summary.contains("s3cret-value"));
        assert_eq!(filter_summary_json(&[]), "[]");
    }

    #[test]
    fn usage_sanitize_truncates_free_text_to_durable_caps() {
        let mut event = UsageEvent::minimal(1, UsageEventKind::BrowsePage);
        event.table_name = Some("t".repeat(100));
        event.filter_summary = Some("f".repeat(5000));
        event.sql_text = Some("s".repeat(9000));
        sanitize_usage_event(&mut event);
        assert_eq!(event.table_name.expect("table").len(), 64);
        assert_eq!(event.filter_summary.expect("summary").len(), 4096);
        assert_eq!(event.sql_text.expect("sql").len(), 8192);
        assert_eq!(truncate_to("héllo", 4), "hél");
    }

    #[test]
    fn usage_hit_path_buffers_without_database_or_sqlite_writes() {
        let (_directory, engine) = open_usage_engine();
        let input = browse_input(50, BrowsePageSize::TwentyFive);
        let key = TableSessionKey {
            session_id: "tab-1".to_owned(),
            profile_id: "missing-profile".to_owned(),
            database: "tenant_a".to_owned(),
            table: "events".to_owned(),
        };
        engine
            .table_sessions
            .lock()
            .expect("sessions should unlock")
            .insert(key, input.clone(), Arc::new(fixture_page(50)));
        let page = engine
            .browse_page_in_session(
                "tab-1".to_owned(),
                "missing-profile".to_owned(),
                "tenant_a".to_owned(),
                "events".to_owned(),
                input,
                false,
                None,
            )
            .expect("cache hit must not need a database");
        assert_eq!(page.offset, 50);
        assert_eq!(usage_buffer_len(&engine), 1);
        assert_eq!(
            usage_row_count(&engine),
            0,
            "the query path must not write SQLite"
        );
    }

    #[test]
    fn session_restore_usage_records_duration() {
        let (_directory, engine) = open_usage_engine();
        engine
            .restore_table_session(
                "tab-1".to_owned(),
                "profile-1".to_owned(),
                "tenant_a".to_owned(),
                "events".to_owned(),
            )
            .expect("restore should succeed");
        let buffer = engine
            .usage_buffer
            .lock()
            .expect("usage buffer should unlock");
        let event = &buffer.back().expect("restore event").event;
        assert_eq!(event.kind, UsageEventKind::SessionRestore);
        assert_eq!(event.cache_hit, Some(false));
        assert!(event.duration_ms.is_some());
    }

    #[test]
    fn elapsed_ms_is_clamped_to_usage_schema_bound() {
        assert!(super::elapsed_ms_u64(std::time::Instant::now()) <= 3_600_000);
    }

    #[test]
    fn usage_flush_on_saver_resolves_names_and_keeps_secrets_out() {
        let (_directory, engine) = open_usage_engine();
        let secret = "s3cret-value";
        engine
            .save_profile(ConnectionProfileInput {
                id: "profile-1".to_owned(),
                name: "analytics-ro".to_owned(),
                host: "db.internal.example".to_owned(),
                port: 3306,
                username: "reader".to_owned(),
                password: secret.to_owned(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Preferred,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("profile should save");
        let mut input = browse_input(0, BrowsePageSize::TwentyFive);
        input.filters.push(TableFilterInput {
            column: "status".to_owned(),
            operator: TableFilterOperator::Equal,
            value: Some(secret.to_owned()),
            second_value: None,
        });
        let event = ExplorerEngine::browse_usage_event(
            "profile-1",
            "tenant_a",
            "events",
            &input,
            false,
            false,
            None,
            None,
            Some(42),
        );
        engine.buffer_usage(event);
        engine
            .write_app_setting("probe.key".to_owned(), "probe-value".to_owned())
            .expect("saver flush must not fail the setting write");
        assert_eq!(usage_buffer_len(&engine), 0);
        let events = engine
            .store
            .lock()
            .expect("store should unlock")
            .usage_events()
            .recent_events(10)
            .expect("usage rows should read");
        assert_eq!(events.len(), 1);
        let stored = &events[0];
        assert_eq!(stored.kind, UsageEventKind::BrowsePage);
        assert_eq!(stored.duration_ms, Some(42));
        assert_eq!(stored.profile_name.as_deref(), Some("analytics-ro"));
        assert_eq!(stored.database_name.as_deref(), Some("tenant_a"));
        assert_eq!(stored.table_name.as_deref(), Some("events"));
        assert_eq!(
            stored.filter_summary.as_deref(),
            Some(r#"[{"c":"status","o":"Equal","v":true}]"#)
        );
        assert!(!stored
            .filter_summary
            .as_deref()
            .unwrap_or_default()
            .contains(secret));
        assert_ne!(stored.profile_name.as_deref(), Some(secret));
    }

    #[test]
    fn usage_keystroke_and_failed_paths_buffer_nothing() {
        let (_directory, engine) = open_usage_engine();
        let completion = engine.complete_sql(
            "profile-1".to_owned(),
            "tenant_a".to_owned(),
            "SELECT ".to_owned(),
            7,
            None,
        );
        assert!(completion.is_err());
        assert_eq!(usage_buffer_len(&engine), 0);

        let query = engine.execute_query(
            "profile-1".to_owned(),
            "tenant_a".to_owned(),
            QueryInput {
                sql: "SELECT 1".to_owned(),
                row_limit: 25,
            },
        );
        assert!(query.is_err());
        assert_eq!(usage_buffer_len(&engine), 0);

        let cell = engine.read_cell(
            "tab-1".to_owned(),
            "profile-1".to_owned(),
            "tenant_a".to_owned(),
            "events".to_owned(),
            CellReadInput {
                target_column: "id".to_owned(),
                primary_key_values: Vec::new(),
            },
        );
        assert!(cell.is_err());
        assert_eq!(usage_buffer_len(&engine), 0);
    }

    #[test]
    fn usage_session_summary_validates_bounds_then_buffers() {
        let (_directory, engine) = open_usage_engine();
        assert!(matches!(
            engine.record_session_summary(65, 100),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            engine.record_session_summary(3, 3_600_001),
            Err(ExplorerError::InvalidProfile)
        ));
        assert_eq!(usage_buffer_len(&engine), 0);
        engine
            .record_session_summary(3, 1_500)
            .expect("summary should buffer");
        assert_eq!(usage_buffer_len(&engine), 1);
        engine
            .write_app_setting("probe.key".to_owned(), "probe-value".to_owned())
            .expect("saver should flush");
        assert_eq!(usage_row_count(&engine), 1);
    }

    #[test]
    fn usage_cleanup_prunes_old_rows_and_reports_counts() {
        let (_directory, engine) = open_usage_engine();
        let old = UsageEvent::minimal(1, UsageEventKind::BrowsePage);
        engine
            .store
            .lock()
            .expect("store should unlock")
            .usage_events()
            .record_batch(&[old])
            .expect("old event should store");
        let record = engine
            .cleanup_usage_events()
            .expect("cleanup should succeed");
        assert!(record.rows_deleted >= 1);
        assert_eq!(usage_row_count(&engine), 0);
    }

    #[test]
    fn usage_buffer_drops_oldest_when_saver_falls_behind() {
        let (_directory, engine) = open_usage_engine();
        for _ in 0..MAX_USAGE_BUFFER_EVENTS + 5 {
            engine.buffer_usage(BufferedUsageEvent {
                event: UsageEvent::minimal(1, UsageEventKind::QueryRun),
                profile_id: None,
            });
        }
        assert_eq!(usage_buffer_len(&engine), MAX_USAGE_BUFFER_EVENTS);
        assert_eq!(
            engine.usage_dropped.load(Ordering::Relaxed),
            5,
            "overflow must be counted, never block the caller"
        );
    }

    #[test]
    fn usage_failed_flush_requeues_batch_for_retry() {
        let (_directory, engine) = open_usage_engine();
        for recorded_at in 1..=3 {
            engine.buffer_usage(BufferedUsageEvent {
                event: UsageEvent::minimal(recorded_at, UsageEventKind::QueryRun),
                profile_id: None,
            });
        }
        // Simulate a transient SQLITE_BUSY by draining exactly as the real
        // flush does, then failing the batch and requeueing it.
        let pending: Vec<BufferedUsageEvent> = engine
            .usage_buffer
            .lock()
            .expect("buffer should unlock")
            .drain(..)
            .collect();
        engine.requeue_usage_events(pending, 3, "persistence");

        assert_eq!(
            usage_buffer_len(&engine),
            3,
            "failed batch must be preserved"
        );
        assert_eq!(engine.usage_dropped.load(Ordering::Relaxed), 0);
        let front: Vec<i64> = engine
            .usage_buffer
            .lock()
            .expect("buffer should unlock")
            .iter()
            .map(|item| item.event.recorded_at)
            .collect();
        assert_eq!(front, vec![1, 2, 3], "requeued order must be preserved");

        // A later successful flush retries and persists all three events.
        engine.flush_usage_buffer();
        assert_eq!(usage_buffer_len(&engine), 0);
        assert_eq!(usage_row_count(&engine), 3);
        assert_eq!(engine.usage_dropped.load(Ordering::Relaxed), 0);
        assert_eq!(engine.usage_flush_failures.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn usage_requeue_respects_buffer_bound_and_counts_drops() {
        let (_directory, engine) = open_usage_engine();
        for recorded_at in 0..MAX_USAGE_BUFFER_EVENTS - 1 {
            engine.buffer_usage(BufferedUsageEvent {
                event: UsageEvent::minimal(
                    i64::try_from(recorded_at).expect("small index"),
                    UsageEventKind::QueryRun,
                ),
                profile_id: None,
            });
        }
        let pending: Vec<BufferedUsageEvent> = (0..3)
            .map(|recorded_at| BufferedUsageEvent {
                event: UsageEvent::minimal(recorded_at, UsageEventKind::QueryRun),
                profile_id: None,
            })
            .collect();
        engine.requeue_usage_events(pending, 3, "persistence");

        assert_eq!(usage_buffer_len(&engine), MAX_USAGE_BUFFER_EVENTS);
        assert_eq!(
            engine.usage_dropped.load(Ordering::Relaxed),
            2,
            "only the overflow beyond the bound is counted as dropped"
        );
    }

    #[test]
    fn usage_requeue_drops_batch_after_repeated_failures() {
        let (_directory, engine) = open_usage_engine();
        for attempt in 0..MAX_USAGE_FLUSH_ATTEMPTS {
            let batch = vec![BufferedUsageEvent {
                event: UsageEvent::minimal(
                    i64::try_from(attempt).expect("small attempt counter"),
                    UsageEventKind::QueryRun,
                ),
                profile_id: None,
            }];
            engine.requeue_usage_events(batch, 1, "persistence");
        }
        assert_eq!(
            engine.usage_flush_failures.load(Ordering::Relaxed),
            MAX_USAGE_FLUSH_ATTEMPTS
        );
        assert_eq!(
            engine.usage_dropped.load(Ordering::Relaxed),
            1,
            "the finally-failed batch is counted once as dropped"
        );
        assert_eq!(
            usage_buffer_len(&engine),
            2,
            "earlier retries are still buffered"
        );
    }

    #[test]
    fn usage_raw_sql_flag_renders_bounded_sql_while_enabled() {
        let (_directory, engine) = open_usage_engine();
        engine
            .save_profile(ConnectionProfileInput {
                id: "profile-1".to_owned(),
                name: "analytics-ro".to_owned(),
                host: "db.internal.example".to_owned(),
                port: 3306,
                username: "reader".to_owned(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Preferred,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("profile should save");
        engine
            .write_cached_schema(
                "profile-1",
                "tenant_a",
                "events",
                &[ColumnDescription {
                    name: "id".to_owned(),
                    data_type: "bigint".to_owned(),
                    nullable: false,
                    column_key: "PRI".to_owned(),
                    is_auto_increment: true,
                }],
                None,
                &[],
            )
            .expect("schema should cache");
        let sql = engine
            .browse_sql_for_usage(
                "profile-1",
                "tenant_a",
                "events",
                &browse_input(0, BrowsePageSize::TwentyFive),
            )
            .expect("flag on with cached columns must render SQL");
        assert!(sql.contains("SELECT"));
        assert!(!sql.contains("s3cret"));
    }

    fn keyset_cursor(value: &str) -> Vec<PrimaryKeyValueInput> {
        vec![PrimaryKeyValueInput {
            column: "id".to_owned(),
            value: value.to_owned(),
        }]
    }

    #[test]
    fn keyset_cursor_is_part_of_table_session_cache_identity_and_bytes() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-keyset");
        let input = bare_browse_input(0);
        let page = tiny_page(9);
        let cursor_a = keyset_cursor("60");
        let cursor_b = keyset_cursor("35");
        let next = keyset_cursor("35");

        let plain_bytes = estimate_table_session_bytes(&key, &input, &page);
        let extra = estimate_continuation_bytes(Some(&cursor_a), Some(&next));
        assert!(extra > 0);
        let evictions = cache.insert_with_cursor(
            key.clone(),
            input.clone(),
            Some(cursor_a.clone()),
            Some(next.clone()),
            Arc::new(page.clone()),
        );
        assert_eq!(evictions, 0);

        // The ordinary OFFSET path must not mistake a keyset page for its hit.
        assert!(cache.matching_page(&key, &input).is_none());
        assert_eq!(cache.probe(&key, &input), None);

        // Same input and same cursor hit; a different cursor is a miss.
        let hit = cache
            .matching_page_with_cursor(&key, &input, Some(&cursor_a))
            .expect("same cursor hits");
        assert_eq!(hit.0.as_ref(), &page);
        assert_eq!(hit.1, Some(next.clone()));
        assert!(cache
            .matching_page_with_cursor(&key, &input, Some(&cursor_b))
            .is_none());
        assert_eq!(
            cache.probe_with_cursor(&key, &input, Some(&cursor_a)),
            Some(9)
        );
        assert_eq!(cache.probe_with_cursor(&key, &input, Some(&cursor_b)), None);
        assert_eq!(cache.stored_bytes, plain_bytes + extra);
    }

    #[test]
    fn keyset_and_offset_pages_with_same_input_do_not_share_a_snapshot() {
        let mut cache = TableSessionCache::default();
        let key = plain_key("tab-mixed");
        let input = bare_browse_input(0);
        let offset_page = tiny_page(3);
        cache.insert(key.clone(), input.clone(), Arc::new(offset_page));
        let cursor = keyset_cursor("25");
        assert!(cache
            .matching_page_with_cursor(&key, &input, Some(&cursor))
            .is_none());

        let keyset_page = tiny_page(4);
        cache.insert_with_cursor(
            key.clone(),
            input.clone(),
            Some(cursor.clone()),
            None,
            Arc::new(keyset_page.clone()),
        );
        assert!(cache.matching_page(&key, &input).is_none());
        assert_eq!(
            cache
                .matching_page_with_cursor(&key, &input, Some(&cursor))
                .map(|(page, next)| (page.as_ref().clone(), next)),
            Some((keyset_page, None))
        );
    }

    fn continuation_test_page(rows: usize) -> my_dbms_connectors::TablePage {
        my_dbms_connectors::TablePage {
            rows: (0..rows)
                .map(|n| {
                    vec![my_dbms_connectors::TableCellValue::SignedInteger(
                        i64::try_from(n).expect("small row index"),
                    )]
                })
                .collect(),
            columns: vec![ColumnDescription {
                name: "id".to_owned(),
                data_type: "bigint".to_owned(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }],
            offset: 0,
            page_size: u32::try_from(rows).expect("small row count"),
            has_more: false,
            metrics: my_dbms_connectors::TableLoadMetrics::default(),
            effective_sort: None,
        }
    }

    #[test]
    fn fetch_query_more_detailed_distinguishes_page_expired_and_unknown() {
        let (_directory, engine) = open_usage_engine();
        let outcome =
            engine
                .query_continuations
                .start_detailed(continuation_test_page(5), 2, 0, false);
        let id = match outcome {
            ContinuationStartOutcome::Buffered { id, .. } => id,
            other => panic!("expected a buffered continuation, got {other:?}"),
        };
        match engine.fetch_query_more_detailed(id, 0) {
            ContinuationFetchOutcome::Page(page) => assert_eq!(page.row_count, 2),
            other => panic!("expected a page, got {other:?}"),
        }

        // Unknown token is never registered.
        assert_eq!(
            engine.fetch_query_more_detailed(id + 10_000, 0),
            ContinuationFetchOutcome::Unknown
        );
        assert!(matches!(
            engine.fetch_query_more(id + 10_000, 0),
            Err(ExplorerError::InvalidQuery)
        ));

        // An idle-swept buffer is reported as expired, still mapping to the
        // legacy InvalidQuery error for old callers.
        engine
            .query_continuations
            .sweep(std::time::Instant::now(), std::time::Duration::ZERO);
        assert_eq!(
            engine.fetch_query_more_detailed(id, 0),
            ContinuationFetchOutcome::Expired
        );
        assert!(matches!(
            engine.fetch_query_more(id, 0),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn fetch_query_more_detailed_reports_a_sacrificed_live_tab() {
        let (_directory, engine) = open_usage_engine();
        let store = &engine.query_continuations;
        let first = store.start_detailed_with_budget(continuation_test_page(5), 2, 0, false, 1);
        let first_id = match first {
            ContinuationStartOutcome::Buffered { id, .. } => id,
            other => panic!("expected first buffer, got {other:?}"),
        };
        let _guard = QueryContinuationGuard::new(Arc::clone(store), first_id);

        let second = store.start_detailed_with_budget(continuation_test_page(5), 2, 0, false, 1);
        assert!(matches!(
            second,
            ContinuationStartOutcome::EvictedLiveTab { .. }
        ));
        assert_eq!(
            engine.fetch_query_more_detailed(first_id, 0),
            ContinuationFetchOutcome::RerunRequired
        );
        assert!(matches!(
            engine.fetch_query_more(first_id, 0),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn export_panic_containment_returns_typed_errors() {
        let engine: Result<(), ExplorerError> = super::catch_export_panic(
            || panic!("forced panic in exported body"),
            ExplorerError::Initialization,
        );
        assert!(matches!(engine, Err(ExplorerError::Initialization)));

        let health: Result<EngineHealth, EngineHealthError> = super::catch_export_panic(
            || panic!("forced panic in health export"),
            EngineHealthError::VersionUnavailable,
        );
        assert!(matches!(health, Err(EngineHealthError::VersionUnavailable)));

        let ok: Result<u32, ExplorerError> =
            super::catch_export_panic(|| Ok(7), ExplorerError::Initialization);
        assert_eq!(ok.expect("normal path passes through"), 7);
    }

    #[test]
    fn every_result_export_body_goes_through_panic_containment() {
        const SOURCE: &str = include_str!("lib.rs");
        let body_after = |signature: &str| -> String {
            let at = SOURCE.find(signature).expect("export signature present");
            SOURCE[at + signature.len()..].chars().take(500).collect()
        };
        let export_attributes = SOURCE
            .lines()
            .filter(|line| line.trim() == "#[uniffi::export]")
            .count();
        assert_eq!(export_attributes, 3);
        for signature in [
            "pub fn engine_health() -> Result<EngineHealth, EngineHealthError> {",
            "pub fn test_draft_connection(input: ConnectionProfileInput) -> Result<(), ExplorerError> {",
            "pub fn open(state_path: String) -> Result<Arc<Self>, ExplorerError> {",
            "pub fn browse_page_in_session(",
            "pub fn browse_page_in_session_with_sorts(",
        ] {
            assert!(
                body_after(signature).contains("catch_export_panic("),
                "export body must use panic containment: {signature}"
            );
        }
        assert!(
            SOURCE.matches("catch_export_panic(").count() >= 50,
            "all Result-returning export bodies must be wrapped"
        );
    }

    #[test]
    fn engine_open_rejects_blank_and_uncreatable_state_paths() {
        assert!(matches!(
            ExplorerEngine::open("   ".to_owned()),
            Err(ExplorerError::InvalidProfile)
        ));
        let directory = tempfile::tempdir().expect("temporary state directory");
        let unreachable = directory.path().join("missing-parent").join("state.sqlite");
        assert!(matches!(
            ExplorerEngine::open(unreachable.to_string_lossy().into_owned()),
            Err(ExplorerError::Persistence)
        ));
    }

    #[test]
    fn timeout_override_dispatch_enforces_bounds_and_round_trips() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");

        assert_eq!(engine.read_connect_timeout_secs().expect("read"), None);
        assert_eq!(engine.read_query_timeout_secs().expect("read"), None);
        for invalid in [0, 601, u32::MAX] {
            assert!(matches!(
                engine.write_connect_timeout_secs(invalid),
                Err(ExplorerError::InvalidConnectionTimeout)
            ));
            assert!(matches!(
                engine.write_query_timeout_secs(invalid),
                Err(ExplorerError::InvalidConnectionTimeout)
            ));
        }

        engine
            .write_connect_timeout_secs(1)
            .expect("lower bound should be accepted");
        engine
            .write_query_timeout_secs(600)
            .expect("upper bound should be accepted");
        assert_eq!(engine.read_connect_timeout_secs().expect("read"), Some(1));
        assert_eq!(engine.read_query_timeout_secs().expect("read"), Some(600));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn malformed_profile_ids_are_rejected_before_any_connection() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        let id = String::new();
        let db = "tenant_a".to_owned();
        let table = "orders".to_owned();
        let browse = browse_input(0, BrowsePageSize::TwentyFive);
        let export = TableExportInput {
            after_primary_key: None,
            offset: 0,
            page_size: 10,
        };
        let query = QueryInput {
            sql: "SELECT 1".to_owned(),
            row_limit: 10,
        };
        let cell = CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![PrimaryKeyValueInput {
                column: "id".to_owned(),
                value: "1".to_owned(),
            }],
            new_value: Some("shipped".to_owned()),
        };
        let read = CellReadInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![PrimaryKeyValueInput {
                column: "id".to_owned(),
                value: "1".to_owned(),
            }],
        };
        let delete = RowDeleteInput {
            rows: vec![RowDeleteRowInput {
                primary_key_values: vec![PrimaryKeyValueInput {
                    column: "id".to_owned(),
                    value: "1".to_owned(),
                }],
            }],
        };

        for error in [
            engine.delete_profile(id.clone()).err(),
            engine.test_profile(id.clone()).err(),
            engine.search_databases(id.clone(), None).err(),
            engine
                .search_database_catalog(id.clone(), None, false)
                .err(),
            engine.resolve_database(id.clone(), db.clone()).err(),
            engine.list_tables(id.clone(), db.clone()).err(),
            engine.table_catalog(id.clone(), db.clone(), false).err(),
            engine
                .describe_table(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .table_overview(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .create_table_sql(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .complete_sql(id.clone(), db.clone(), "select ".to_owned(), 7, None)
                .err(),
            engine
                .browse_page(id.clone(), db.clone(), table.clone(), browse.clone(), None)
                .err(),
            engine
                .export_table_page(id.clone(), db.clone(), table.clone(), export, None)
                .err(),
            engine
                .estimate_table_rows(id.clone(), db.clone(), table.clone(), browse.clone())
                .err(),
            engine
                .count_table_rows(id.clone(), db.clone(), table.clone(), browse.clone())
                .err(),
            engine
                .browse_page_in_session(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    browse.clone(),
                    false,
                    None,
                )
                .err(),
            engine
                .browse_page_in_session_with_sorts(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    browse.clone(),
                    Vec::new(),
                    false,
                    None,
                )
                .err(),
            engine
                .browse_first_page(id.clone(), db.clone(), table.clone(), 25)
                .err(),
            engine
                .refresh_table_schema(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .update_cell(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    cell.clone(),
                )
                .err(),
            engine
                .read_cell(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    read,
                )
                .err(),
            engine
                .delete_rows(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    delete.clone(),
                )
                .err(),
            engine
                .preview_cell_update(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    cell.clone(),
                )
                .err(),
            engine
                .preview_row_delete(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    delete.clone(),
                )
                .err(),
            engine
                .update_cell_guarded(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    cell,
                    None,
                    false,
                )
                .err(),
            engine.begin_export_snapshot(id.clone()).err(),
            engine
                .execute_query(id.clone(), db.clone(), query.clone())
                .err(),
            engine
                .execute_query_with_run_token(id.clone(), db.clone(), query.clone(), 7)
                .err(),
            engine
                .execute_query_continuation(id.clone(), db.clone(), query.clone())
                .err(),
            engine
                .execute_query_continuation_with_run_token(id.clone(), db.clone(), query.clone(), 7)
                .err(),
            engine
                .execute_query_continuation_detailed(id.clone(), db.clone(), query.clone())
                .err(),
            engine
                .execute_query_continuation_detailed_with_run_token(
                    id.clone(),
                    db.clone(),
                    query,
                    7,
                )
                .err(),
            engine
                .execute_explain(id.clone(), db.clone(), "SELECT 1".to_owned(), false)
                .err(),
            engine.reconnect_profile(id.clone()).err(),
            engine.mysql_connection_id(id.clone()).err(),
            engine.mysql_connection_id_for_run(id.clone(), 7).err(),
            engine.cancel_mysql_query(id.clone(), 7).err(),
            engine.cancel_mysql_query_for_run(id.clone(), 7).err(),
            engine
                .browse_keyset_page_in_session(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    browse,
                    None,
                    false,
                    None,
                )
                .err(),
        ] {
            assert!(
                matches!(error, Some(ExplorerError::InvalidProfile)),
                "every malformed profile id must be refused before a connection: {error:?}"
            );
        }
        assert!(matches!(
            engine.clear_table_session(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            engine.fetch_query_more(0, 0),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn unknown_profile_is_reported_before_any_database_work() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        let id = "profile-missing".to_owned();
        let db = "tenant_a".to_owned();
        let table = "orders".to_owned();
        let browse = browse_input(0, BrowsePageSize::TwentyFive);
        let query = QueryInput {
            sql: "SELECT 1".to_owned(),
            row_limit: 10,
        };
        let cell = CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![PrimaryKeyValueInput {
                column: "id".to_owned(),
                value: "1".to_owned(),
            }],
            new_value: None,
        };

        for error in [
            engine.test_profile(id.clone()).err(),
            engine.search_databases(id.clone(), None).err(),
            engine.resolve_database(id.clone(), db.clone()).err(),
            engine.list_tables(id.clone(), db.clone()).err(),
            engine
                .describe_table(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .table_overview(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .create_table_sql(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .complete_sql(id.clone(), db.clone(), "select ".to_owned(), 7, None)
                .err(),
            engine
                .browse_page(id.clone(), db.clone(), table.clone(), browse.clone(), None)
                .err(),
            engine
                .estimate_table_rows(id.clone(), db.clone(), table.clone(), browse.clone())
                .err(),
            engine
                .count_table_rows(id.clone(), db.clone(), table.clone(), browse.clone())
                .err(),
            engine
                .export_table_page(
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    TableExportInput {
                        after_primary_key: None,
                        offset: 0,
                        page_size: 10,
                    },
                    None,
                )
                .err(),
            engine
                .browse_page_in_session(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    browse.clone(),
                    false,
                    None,
                )
                .err(),
            engine
                .browse_first_page(id.clone(), db.clone(), table.clone(), 25)
                .err(),
            engine
                .refresh_table_schema(id.clone(), db.clone(), table.clone())
                .err(),
            engine
                .update_cell_guarded(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    cell,
                    None,
                    false,
                )
                .err(),
            engine.begin_export_snapshot(id.clone()).err(),
            engine
                .execute_query(id.clone(), db.clone(), query.clone())
                .err(),
            engine
                .execute_query_continuation(id.clone(), db.clone(), query)
                .err(),
            engine
                .execute_explain(id.clone(), db.clone(), "SELECT 1".to_owned(), false)
                .err(),
            engine.reconnect_profile(id.clone()).err(),
            engine
                .browse_keyset_page_in_session(
                    "tab-a".to_owned(),
                    id.clone(),
                    db.clone(),
                    table.clone(),
                    browse,
                    None,
                    false,
                    None,
                )
                .err(),
        ] {
            assert!(
                matches!(error, Some(ExplorerError::ProfileNotFound)),
                "unknown profile must be refused before a connection: {error:?}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn exported_session_methods_restore_probe_and_clear_without_a_connection() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        let session = "tab-a".to_owned();
        let profile = "profile-a".to_owned();
        let db = "tenant_a".to_owned();
        let table = "orders".to_owned();
        let key = session_key_parts(&session, &profile, &db, &table);
        let input = bare_browse_input(0);
        let page = Arc::new(tiny_page(7));
        engine
            .table_sessions
            .lock()
            .expect("session cache should unlock")
            .insert(key.clone(), input.clone(), Arc::clone(&page));

        assert_eq!(
            engine
                .probe_table_session(
                    session.clone(),
                    profile.clone(),
                    db.clone(),
                    table.clone(),
                    input.clone(),
                )
                .expect("probe should succeed"),
            Some(7)
        );
        assert_eq!(
            engine
                .probe_table_session(
                    session.clone(),
                    profile.clone(),
                    db.clone(),
                    table.clone(),
                    bare_browse_input(25),
                )
                .expect("probe should succeed"),
            None,
            "a different offset must miss the retained page"
        );
        let restored = engine
            .restore_table_session(session.clone(), profile.clone(), db.clone(), table.clone())
            .expect("restore should succeed")
            .expect("cached page should restore");
        assert_eq!(restored.input, input);
        assert_eq!(restored.page.schema_generation, 7);

        let hit = engine
            .browse_page_in_session(
                session.clone(),
                profile.clone(),
                db.clone(),
                table.clone(),
                input.clone(),
                false,
                Some(7),
            )
            .expect("cached browse should succeed");
        assert_eq!(hit.row_count, 1);
        assert!(hit.columns.is_none(), "known schema must be omitted");
        let sorted_hit = engine
            .browse_page_in_session_with_sorts(
                session.clone(),
                profile.clone(),
                db.clone(),
                table.clone(),
                input.clone(),
                Vec::new(),
                false,
                Some(7),
            )
            .expect("cached multi-sort browse should succeed");
        assert_eq!(sorted_hit.schema_generation, 7);

        let keyset_session = "tab-keyset".to_owned();
        let keyset_key = session_key_parts(&keyset_session, &profile, &db, &table);
        let cursor = vec![PrimaryKeyValueInput {
            column: "id".to_owned(),
            value: "1".to_owned(),
        }];
        let next_cursor = vec![PrimaryKeyValueInput {
            column: "id".to_owned(),
            value: "2".to_owned(),
        }];
        engine
            .table_sessions
            .lock()
            .expect("session cache should unlock")
            .insert_with_cursor(
                keyset_key,
                input.clone(),
                Some(cursor.clone()),
                Some(next_cursor.clone()),
                Arc::clone(&page),
            );
        let keyset = engine
            .browse_keyset_page_in_session(
                keyset_session.clone(),
                profile.clone(),
                db.clone(),
                table.clone(),
                input.clone(),
                Some(cursor),
                false,
                Some(7),
            )
            .expect("cached keyset page should succeed");
        assert_eq!(keyset.next_primary_key, Some(next_cursor));
        assert_eq!(keyset.page.schema_generation, 7);

        engine
            .clear_table_session(session.clone())
            .expect("clear should succeed");
        assert!(engine
            .restore_table_session(session, profile, db, table)
            .expect("restore should succeed")
            .is_none());
    }

    #[test]
    fn explain_gate_refuses_analyze_for_non_read_statements() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        assert!(matches!(
            engine.execute_explain(String::new(), "db".to_owned(), "SELECT 1".to_owned(), false),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            engine.execute_explain(
                "profile-a".to_owned(),
                "db".to_owned(),
                "DELETE FROM orders".to_owned(),
                true,
            ),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    fn render_browse_sql_is_pure_and_rejects_an_empty_schema() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        let columns = fixture_columns()
            .into_iter()
            .map(super::column_record)
            .collect::<Vec<_>>();
        let sql = engine
            .render_browse_sql(
                "tenant_a".to_owned(),
                "orders".to_owned(),
                columns,
                browse_input(25, BrowsePageSize::TwentyFive),
            )
            .expect("valid schema should render");
        assert!(sql.contains("orders"));
        assert!(sql.contains("25"), "offset must be inlined: {sql}");
        assert!(matches!(
            engine.render_browse_sql(
                "tenant_a".to_owned(),
                "orders".to_owned(),
                Vec::new(),
                TableBrowseInput {
                    filters: vec![TableFilterInput {
                        column: "missing".to_owned(),
                        operator: TableFilterOperator::Equal,
                        value: Some("x".to_owned()),
                        second_value: None,
                    }],
                    ..browse_input(0, BrowsePageSize::TwentyFive)
                },
            ),
            Err(ExplorerError::Explorer)
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn connector_error_mappers_preserve_redacted_categories() {
        let timeout = ConnectorError::OperationTimedOut { operation: "query" };
        let connection = ConnectorError::ConnectionFailed { operation: "query" };
        let read_only = ConnectorError::ReadOnly;
        let invalid_identifier = ConnectorError::InvalidIdentifier { kind: "column" };
        let bound = ConnectorError::BoundExceeded {
            kind: "rows",
            maximum: 100,
        };
        let mismatch = ConnectorError::RowCountMismatch {
            expected: 1,
            actual: 2,
        };
        let decode = ConnectorError::CellDecode;
        let no_columns = ConnectorError::TableHasNoColumns;

        assert!(matches!(
            super::map_connector_error(&timeout),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_connector_error(&connection),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_connector_error(&bound),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_connector_error(&decode),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_connector_error(&no_columns),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_connector_error(&ConnectorError::InvalidBrowseRequest),
            ExplorerError::Explorer
        ));

        assert!(matches!(
            super::map_query_error(&connection),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_query_error(&bound),
            ExplorerError::InvalidQuery
        ));
        assert!(matches!(
            super::map_query_error(&ConnectorError::InvalidQuery),
            ExplorerError::InvalidQuery
        ));
        assert!(matches!(
            super::map_query_error(&decode),
            ExplorerError::QueryDecode
        ));

        assert!(matches!(
            super::map_export_error(&timeout),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_export_error(&ConnectorError::InvalidBrowseRequest),
            ExplorerError::InvalidQuery
        ));
        assert!(matches!(
            super::map_export_error(&no_columns),
            ExplorerError::QueryDecode
        ));
        assert!(matches!(
            super::map_export_error(&ConnectorError::DatabaseOperation {
                operation: "export"
            }),
            ExplorerError::Explorer
        ));

        assert!(matches!(
            super::map_cell_update_error(&read_only),
            ExplorerError::ReadOnly
        ));
        assert!(matches!(
            super::map_cell_update_error(&invalid_identifier),
            ExplorerError::InvalidCellUpdate
        ));
        assert!(matches!(
            super::map_cell_update_error(&ConnectorError::TableHasNoPrimaryKey),
            ExplorerError::InvalidCellUpdate
        ));
        assert!(matches!(
            super::map_cell_update_error(&mismatch),
            ExplorerError::RowCountMismatch
        ));
        assert!(matches!(
            super::map_cell_update_error(&connection),
            ExplorerError::Connection
        ));

        assert!(matches!(
            super::map_row_delete_error(&read_only),
            ExplorerError::ReadOnly
        ));
        assert!(matches!(
            super::map_row_delete_error(&ConnectorError::InvalidRowDelete),
            ExplorerError::InvalidRowDelete
        ));
        assert!(matches!(
            super::map_row_delete_error(&ConnectorError::InvalidIdentifier { kind: "row" }),
            ExplorerError::InvalidRowDelete
        ));
        assert!(matches!(
            super::map_row_delete_error(&mismatch),
            ExplorerError::RowCountMismatch
        ));
        assert!(matches!(
            super::map_row_delete_error(&timeout),
            ExplorerError::OperationTimedOut
        ));

        assert!(matches!(
            super::map_connection_error(&timeout),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_connection_error(&ConnectorError::DatabaseOperation { operation: "test" }),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_connection_error(&read_only),
            ExplorerError::Connection
        ));
    }

    fn live_engine_and_profile() -> (
        tempfile::TempDir,
        std::sync::Arc<ExplorerEngine>,
        String,
        String,
    ) {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine should open");
        let database = std::env::var("MYSQL_TEST_DATABASE").expect("database must be set");
        let mut profile = input("");
        profile.host = std::env::var("MYSQL_TEST_HOST").expect("host must be set");
        profile.port = std::env::var("MYSQL_TEST_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3306);
        profile.username = std::env::var("MYSQL_TEST_USERNAME").unwrap_or_default();
        profile.password = std::env::var("MYSQL_TEST_PASSWORD").unwrap_or_default();
        profile.tls_mode = ProfileTlsMode::Disabled;
        profile.access_mode = ProfileAccessMode::ReadWrite;
        profile.default_database = Some(database.clone());
        let saved = engine.save_profile(profile).expect("profile should save");
        (directory, engine, saved.id, database)
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_read_dispatch_covers_export_count_explain_and_browse_sessions() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let table = "composite_pk".to_owned();

        let catalog = engine
            .table_catalog(profile_id.clone(), database.clone(), false)
            .expect("table catalog should load");
        assert!(catalog.tables.contains(&table));
        let refreshed = engine
            .search_database_catalog(profile_id.clone(), Some(database.clone()), true)
            .expect("forced database catalog refresh should succeed");
        assert!(refreshed.databases.contains(&database));

        let estimate = engine
            .estimate_table_rows(
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
            )
            .expect("optimizer estimate should succeed");
        assert!(!estimate.is_exact);
        let exact = engine
            .count_table_rows(
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
            )
            .expect("exact count should succeed");
        assert_eq!(exact.value, 4);

        let columns = engine
            .describe_table(profile_id.clone(), database.clone(), table.clone())
            .expect("schema should load");
        let sql = engine
            .render_browse_sql(
                database.clone(),
                table.clone(),
                columns,
                browse_input(25, BrowsePageSize::TwentyFive),
            )
            .expect("browse SQL should render");
        assert!(sql.contains("composite_pk"));

        let export = TableExportInput {
            after_primary_key: None,
            offset: 0,
            page_size: 25,
        };
        assert!(matches!(
            engine.export_table_page(
                profile_id.clone(),
                database.clone(),
                table.clone(),
                TableExportInput {
                    page_size: 10,
                    ..export.clone()
                },
                None,
            ),
            Err(ExplorerError::InvalidQuery)
        ));
        let first_export = engine
            .export_table_page(
                profile_id.clone(),
                database.clone(),
                table.clone(),
                export.clone(),
                None,
            )
            .expect("unbounded-value export page should succeed");
        assert_eq!(first_export.row_count, 4);
        assert!(!first_export.has_more);
        assert!(first_export.next_primary_key.is_none());

        let wide_table = "wide_rows".to_owned();
        let wide_first = engine
            .export_table_page(
                profile_id.clone(),
                database.clone(),
                wide_table.clone(),
                export.clone(),
                None,
            )
            .expect("first wide export page should succeed");
        assert_eq!(wide_first.row_count, 25);
        let cursor = wide_first
            .next_primary_key
            .clone()
            .expect("a partial export must hand back a cursor");
        let wide_second = engine
            .export_table_page(
                profile_id.clone(),
                database.clone(),
                wide_table,
                TableExportInput {
                    after_primary_key: Some(cursor),
                    offset: 0,
                    page_size: 25,
                },
                None,
            )
            .expect("second wide export page should succeed");
        assert_eq!(wide_second.row_count, 25);
        assert!(wide_second.has_more);

        if let Some(mut snapshot) = engine
            .begin_export_snapshot(profile_id.clone())
            .expect("snapshot request should succeed")
        {
            let snapshot_page = engine
                .export_table_page_in_snapshot(
                    &mut snapshot,
                    profile_id.clone(),
                    database.clone(),
                    table.clone(),
                    export,
                    None,
                )
                .expect("snapshot export page should succeed");
            assert!(
                snapshot_page.row_count > 0 && snapshot_page.columns.is_some(),
                "snapshot export must return real rows and columns"
            );
            engine.runtime.block_on(async move { drop(snapshot) });
        }

        let _plain_plan = engine
            .execute_explain(
                profile_id.clone(),
                database.clone(),
                format!("SELECT * FROM {table}"),
                false,
            )
            .expect("plain EXPLAIN should succeed");
        let _analyzed_plan = engine
            .execute_explain(
                profile_id.clone(),
                database.clone(),
                format!("SELECT * FROM {table}"),
                true,
            )
            .expect("EXPLAIN ANALYZE should succeed for a read");

        let session = "live-read-tab".to_owned();
        let first = engine
            .browse_page_in_session(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                false,
                None,
            )
            .expect("first session page should succeed");
        assert_eq!(first.offset, 0);
        assert_eq!(
            engine
                .probe_table_session(
                    session.clone(),
                    profile_id.clone(),
                    database.clone(),
                    table.clone(),
                    browse_input(0, BrowsePageSize::TwentyFive),
                )
                .expect("probe should succeed"),
            Some(first.schema_generation)
        );
        let restored = engine
            .restore_table_session(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
            )
            .expect("restore should succeed")
            .expect("fetched page should be restored");
        assert_eq!(restored.input, browse_input(0, BrowsePageSize::TwentyFive));

        let sorted = engine
            .browse_page_in_session_with_sorts(
                "live-sorted-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                vec![sort("external_id", false)],
                false,
                None,
            )
            .expect("multi-sort session page should succeed");
        assert!(sorted.row_count > 0);

        let keyset = engine
            .browse_keyset_page_in_session(
                "live-keyset-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                "wide_rows".to_owned(),
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
                false,
                None,
            )
            .expect("keyset session page should succeed");
        assert!(
            keyset.next_primary_key.is_some(),
            "keyset cursor missing: rows={} has_more={}",
            keyset.page.row_count,
            keyset.page.has_more
        );
        engine
            .clear_table_session(session)
            .expect("session clear should succeed");
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_write_dispatch_covers_previews_guarded_write_and_delete() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let table = "composite_pk".to_owned();
        let session = "live-write-tab".to_owned();
        let target = vec![
            PrimaryKeyValueInput {
                column: "tenant_id".to_owned(),
                value: "1".to_owned(),
            },
            PrimaryKeyValueInput {
                column: "external_id".to_owned(),
                value: "alpha".to_owned(),
            },
        ];
        let update = CellUpdateInput {
            target_column: "note".to_owned(),
            primary_key_values: target.clone(),
            new_value: Some("first tenant row".to_owned()),
        };
        let preview = engine
            .preview_cell_update(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                update.clone(),
            )
            .expect("update preview should render");
        assert!(preview.contains("UPDATE"), "unexpected preview: {preview}");
        assert!(preview.contains("composite_pk"));

        let loaded = engine
            .read_cell(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                CellReadInput {
                    target_column: "note".to_owned(),
                    primary_key_values: target.clone(),
                },
            )
            .expect("full cell should load")
            .expect("seeded value should exist");
        assert_eq!(loaded, "first tenant row");

        let guarded = engine
            .update_cell_guarded(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                update.clone(),
                Some(loaded),
                false,
            )
            .expect("guarded write should succeed");
        assert!(matches!(guarded, super::GuardedCellWriteOutcome::Written));
        engine
            .update_cell(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                update,
            )
            .expect("unguarded write should succeed");

        let doomed = [PrimaryKeyValueInput {
            column: "tenant_id".to_owned(),
            value: "2".to_owned(),
        }];
        let doomed = [
            doomed[0].clone(),
            PrimaryKeyValueInput {
                column: "external_id".to_owned(),
                value: "omega".to_owned(),
            },
        ];
        let delete = RowDeleteInput {
            rows: vec![RowDeleteRowInput {
                primary_key_values: doomed.to_vec(),
            }],
        };
        let delete_preview = engine
            .preview_row_delete(
                session.clone(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                delete.clone(),
            )
            .expect("delete preview should render");
        assert_eq!(delete_preview.len(), 1);
        assert!(delete_preview[0].contains("DELETE FROM"));
        assert_eq!(
            engine
                .delete_rows(
                    session,
                    profile_id.clone(),
                    database.clone(),
                    table.clone(),
                    delete.clone(),
                )
                .expect("delete should succeed"),
            1
        );

        engine
            .execute_query(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "INSERT INTO composite_pk (tenant_id, external_id, note, score) VALUES (2, 'omega', 'last', 0.00)".to_owned(),
                    row_limit: 10,
                },
            )
            .expect("write statement should succeed");
        assert_eq!(
            engine
                .count_table_rows(
                    profile_id,
                    database,
                    table,
                    browse_input(0, BrowsePageSize::TwentyFive),
                )
                .expect("restored row count should be exact")
                .value,
            4
        );
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    fn live_mysql_query_continuation_dispatch_buffers_and_fetches_more() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let query = QueryInput {
            sql: "SELECT * FROM wide_rows".to_owned(),
            row_limit: 5,
        };
        let start = engine
            .execute_query_continuation_detailed(profile_id.clone(), database.clone(), query)
            .expect("continuation should start");
        match start {
            super::QueryContinuationStartOutcome::Started { page, guard }
            | super::QueryContinuationStartOutcome::EvictedLiveTab { page, guard, .. } => {
                assert_eq!(page.row_count, 5);
                let id = guard.id();
                assert!(matches!(
                    engine.fetch_query_more_detailed(id, u64::from(page.row_count)),
                    ContinuationFetchOutcome::Page(_)
                ));
                drop(guard);
                assert!(matches!(
                    engine.fetch_query_more_detailed(id, u64::from(page.row_count)),
                    ContinuationFetchOutcome::Unknown
                ));
            }
            super::QueryContinuationStartOutcome::SinglePage { .. } => {
                panic!("expected a buffered continuation")
            }
        }

        let tracked = engine
            .execute_query_continuation_with_run_token(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "SELECT * FROM wide_rows".to_owned(),
                    row_limit: 5,
                },
                77,
            )
            .expect("tracked continuation should start");
        assert!(tracked.guard.is_some());
        drop(tracked);
        assert!(engine
            .mysql_connection_id_for_run(profile_id.clone(), 77)
            .is_err());
        assert!(matches!(
            engine
                .cancel_mysql_query_for_run(profile_id, 77)
                .expect("cancel after completion should be typed"),
            MysqlCancelOutcome::AlreadyFinished
        ));
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    fn live_mysql_connection_tests_cover_saved_draft_and_missing_database_paths() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        engine
            .test_profile(profile_id.clone())
            .expect("saved profile should test");
        engine
            .reconnect_profile(profile_id.clone())
            .expect("reconnect should rebuild the pool");

        let mut live = input("");
        live.host = std::env::var("MYSQL_TEST_HOST").expect("host must be set");
        live.port = std::env::var("MYSQL_TEST_PORT")
            .expect("port must be set")
            .parse()
            .expect("port parses");
        live.username = std::env::var("MYSQL_TEST_USERNAME").unwrap_or_default();
        live.password = std::env::var("MYSQL_TEST_PASSWORD").unwrap_or_default();
        live.tls_mode = ProfileTlsMode::Disabled;
        live.access_mode = ProfileAccessMode::ReadWrite;
        live.default_database = Some(database.clone());
        engine
            .test_connection(live.clone())
            .expect("draft connection should test");
        test_draft_connection(live.clone()).expect("free draft connection should test");

        // A saved profile reuses its stored credential when the caller does not
        // supply a replacement, even if the form carries a stale password.
        let mut saved_input = live.clone();
        saved_input.id = profile_id.clone();
        saved_input.replace_saved_password = false;
        saved_input.password = "not-the-stored-password".to_owned();
        engine
            .test_connection(saved_input)
            .expect("saved credential should be used");

        let mut missing = live;
        missing.id = "profile-missing-database".to_owned();
        missing.default_database = Some("mydbms_it_database_does_not_exist".to_owned());
        let missing_id = engine
            .save_profile(missing.clone())
            .expect("missing-database profile saves")
            .id;
        assert!(matches!(
            engine.test_profile(missing_id.clone()),
            Err(ExplorerError::Explorer)
        ));
        assert!(matches!(
            engine.test_connection(missing),
            Err(ExplorerError::Explorer)
        ));

        // D1 needs no live server to resolve a target; its wrangler probe fails
        // locally but the connection-test branch itself still runs.
        let _ = test_draft_connection(d1_input(Some("shop1-prod")));
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_missing_table_errors_keep_their_typed_categories() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let ghost = "mydbms_it_missing_table".to_owned();
        engine
            .write_cached_schema(
                &profile_id,
                &database,
                &ghost,
                &fixture_columns(),
                None,
                &[],
            )
            .expect("ghost schema should be cached");
        let target = vec![PrimaryKeyValueInput {
            column: "id".to_owned(),
            value: "1".to_owned(),
        }];
        let export = TableExportInput {
            after_primary_key: None,
            offset: 0,
            page_size: 10,
        };

        assert!(engine
            .estimate_table_rows(
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
            )
            .is_err());
        assert!(engine
            .count_table_rows(
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
            )
            .is_err());
        assert!(engine
            .create_table_sql(profile_id.clone(), database.clone(), ghost.clone())
            .is_err());
        let _ = engine.table_overview(profile_id.clone(), database.clone(), ghost.clone());
        assert!(engine
            .export_table_page(
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                export.clone(),
                None,
            )
            .is_err());
        assert!(engine
            .read_cell(
                "ghost-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                CellReadInput {
                    target_column: "id".to_owned(),
                    primary_key_values: target.clone(),
                },
            )
            .is_err());
        let update = CellUpdateInput {
            target_column: "id".to_owned(),
            primary_key_values: target.clone(),
            new_value: Some("2".to_owned()),
        };
        assert!(engine
            .update_cell(
                "ghost-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                update.clone(),
            )
            .is_err());
        assert!(engine
            .preview_cell_update(
                "ghost-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                update,
            )
            .is_err());
        let delete = RowDeleteInput {
            rows: vec![RowDeleteRowInput {
                primary_key_values: target,
            }],
        };
        assert!(engine
            .delete_rows(
                "ghost-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                delete.clone(),
            )
            .is_err());
        assert!(engine
            .preview_row_delete(
                "ghost-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                delete,
            )
            .is_err());
        assert!(engine
            .resolve_database(profile_id.clone(), ghost.clone())
            .expect("resolve should answer")
            .is_none());
        if let Some(mut snapshot) = engine
            .begin_export_snapshot(profile_id.clone())
            .expect("snapshot should start")
        {
            assert!(engine
                .export_table_page_in_snapshot(
                    &mut snapshot,
                    profile_id,
                    database,
                    ghost,
                    export,
                    None,
                )
                .is_err());
            engine.runtime.block_on(async move { drop(snapshot) });
        }
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_continuation_writes_and_live_tab_eviction_are_typed() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();

        // A no-op DDL still takes the whole-database invalidation path without
        // changing the shared fixture schema other live tests compare.
        let whole_database = engine
            .execute_query_continuation_detailed(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "DROP VIEW IF EXISTS mydbms_it_missing_view".to_owned(),
                    row_limit: 1,
                },
            )
            .expect("DDL should execute through the continuation path");
        assert!(matches!(
            whole_database,
            super::QueryContinuationStartOutcome::SinglePage { .. }
        ));
        let tables = engine
            .execute_query_continuation_detailed(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "UPDATE composite_pk SET note = note WHERE tenant_id = 999".to_owned(),
                    row_limit: 1,
                },
            )
            .expect("write should execute through the continuation path");
        assert!(matches!(
            tables,
            super::QueryContinuationStartOutcome::SinglePage { .. }
        ));
        assert!(engine
            .execute_query_continuation_detailed(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "ALTER TABLE mydbms_it_missing_table ADD COLUMN note INT".to_owned(),
                    row_limit: 1,
                },
            )
            .is_err());

        let tracked = engine
            .execute_query_continuation_detailed_with_run_token(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "SELECT * FROM wide_rows".to_owned(),
                    row_limit: 2,
                },
                303,
            )
            .expect("tracked continuation should start");
        assert!(matches!(
            tracked,
            super::QueryContinuationStartOutcome::Started { .. }
                | super::QueryContinuationStartOutcome::EvictedLiveTab { .. }
        ));
        assert!(engine
            .mysql_connection_id_for_run(profile_id.clone(), 303)
            .is_err());

        // Fill every continuation slot with a live guard so the next buffer
        // must sacrifice one and report the eviction rather than silently
        // invalidating an open console tab.
        let guards: Vec<QueryContinuationGuard> = (0..7)
            .map(|_| {
                let outcome = engine.query_continuations.start_detailed(
                    continuation_test_page(5),
                    2,
                    0,
                    false,
                );
                match outcome {
                    ContinuationStartOutcome::Buffered { id, .. } => {
                        QueryContinuationGuard::new(Arc::clone(&engine.query_continuations), id)
                    }
                    other => panic!("expected a buffered continuation, got {other:?}"),
                }
            })
            .collect();
        let evicted = engine
            .execute_query_continuation_detailed(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "SELECT * FROM wide_rows".to_owned(),
                    row_limit: 2,
                },
            )
            .expect("continuation should start after eviction");
        assert!(matches!(
            evicted,
            super::QueryContinuationStartOutcome::EvictedLiveTab { .. }
        ));
        assert!(matches!(
            engine.execute_query_continuation(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "SELECT * FROM wide_rows".to_owned(),
                    row_limit: 2,
                },
            ),
            Ok(super::QueryContinuationStart { guard: Some(_), .. })
        ));
        drop(guards);
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_metadata_and_cancel_guards_cover_query_paths() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let ddl = engine
            .create_table_sql(
                profile_id.clone(),
                database.clone(),
                "composite_pk".to_owned(),
            )
            .expect("server DDL should load");
        assert!(ddl.contains("CREATE TABLE"));
        let foreign_keys = engine
            .ensure_foreign_keys(&profile_id, &database, "composite_pk")
            .expect("foreign keys should load");
        assert!(foreign_keys.is_empty());
        assert!(engine
            .ensure_foreign_keys(&profile_id, &database, "composite_pk")
            .expect("memoized foreign keys should load")
            .is_empty());

        // A table without a primary key cannot serve a cell read; the connector
        // failure must keep its stable typed category across the FFI boundary.
        assert!(matches!(
            engine.read_cell(
                "no-pk-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                "no_pk".to_owned(),
                CellReadInput {
                    target_column: "label".to_owned(),
                    primary_key_values: Vec::new(),
                },
            ),
            Err(ExplorerError::InvalidCellUpdate)
        ));

        let mut read_only = input("");
        read_only.id = "live-read-only".to_owned();
        read_only.host = std::env::var("MYSQL_TEST_HOST").expect("host must be set");
        read_only.port = std::env::var("MYSQL_TEST_PORT")
            .expect("port must be set")
            .parse()
            .expect("port parses");
        read_only.username = std::env::var("MYSQL_TEST_USERNAME").unwrap_or_default();
        read_only.password = std::env::var("MYSQL_TEST_PASSWORD").unwrap_or_default();
        read_only.tls_mode = ProfileTlsMode::Disabled;
        read_only.default_database = Some(database.clone());
        read_only.access_mode = ProfileAccessMode::ReadOnly;
        let read_only_id = engine
            .save_profile(read_only)
            .expect("read-only profile saves")
            .id;
        let denied = engine.execute_query(
            read_only_id,
            database.clone(),
            QueryInput {
                sql: "DELETE FROM composite_pk WHERE tenant_id = 999".to_owned(),
                row_limit: 1,
            },
        );
        assert!(denied.is_err(), "read-only profile must refuse a write");

        let tracked = engine
            .execute_query_with_run_token(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "SELECT 1".to_owned(),
                    row_limit: 1,
                },
                91,
            )
            .expect("tracked query should run");
        assert_eq!(tracked.row_count, 1);
        assert!(engine
            .mysql_connection_id_for_run(profile_id.clone(), 91)
            .is_err());
        let connection_id = engine
            .mysql_connection_id(profile_id.clone())
            .expect("the tracked query should have captured a connection id");
        let (slot, guard) = engine
            .register_query_run_connection_id(&profile_id, 92)
            .expect("run registration should succeed");
        *slot.lock().expect("capture slot should unlock") = Some(connection_id);
        let _ = engine
            .cancel_mysql_query_for_run(profile_id.clone(), 92)
            .expect("resolved cancellation should be typed");
        drop(guard);
        assert!(engine
            .execute_query(
                profile_id.clone(),
                database.clone(),
                QueryInput {
                    sql: "ALTER TABLE mydbms_it_missing_table ADD COLUMN note INT".to_owned(),
                    row_limit: 1,
                },
            )
            .is_err());
        assert!(matches!(
            engine.cancel_mysql_query(profile_id.clone(), 0),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            engine.cancel_mysql_query_for_run(profile_id.clone(), 91),
            Ok(MysqlCancelOutcome::AlreadyFinished)
        ));
        assert!(matches!(
            engine.execute_explain(
                profile_id.clone(),
                database.clone(),
                "DELETE FROM composite_pk".to_owned(),
                true,
            ),
            Err(ExplorerError::InvalidQuery)
        ));

        let d1 = engine
            .save_profile(d1_input(Some("shop1-prod")))
            .expect("D1 profile saves");
        assert!(matches!(
            engine.cancel_mysql_query(d1.id.clone(), 1),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            engine.mysql_connection_id_for_run(d1.id.clone(), 1),
            Err(ExplorerError::InvalidQuery)
        ));
        assert!(matches!(
            engine.cancel_mysql_query_for_run(d1.id, 1),
            Err(ExplorerError::InvalidQuery)
        ));
    }

    #[test]
    #[ignore = "requires the seeded MySQL integration container"]
    #[allow(clippy::too_many_lines)]
    fn live_mysql_stale_schema_retries_cover_fresh_state_and_cache_evictions() {
        let (_directory, engine, profile_id, database) = live_engine_and_profile();
        let table = "composite_pk".to_owned();
        let stale = vec![ColumnDescription {
            name: "missing_column".to_owned(),
            data_type: "varchar(16)".to_owned(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        }];

        engine
            .invalidate_explorer(&profile_id)
            .expect("schema memo should be cleared");
        engine
            .write_cached_schema(&profile_id, &database, &table, &stale, None, &[])
            .expect("stale schema should cache");
        let recovered = engine
            .browse_page(
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
            )
            .expect("fresh-state retry should recover from stale columns");
        assert!(recovered.row_count > 0);

        engine
            .invalidate_explorer(&profile_id)
            .expect("schema memo should be cleared again");
        engine
            .write_cached_schema(&profile_id, &database, &table, &stale, None, &[])
            .expect("stale schema should cache again");
        let sorted = engine
            .browse_page_in_session_with_sorts(
                "stale-sorted-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                vec![sort("external_id", false)],
                false,
                None,
            )
            .expect("sorted fresh-state retry should recover");
        assert!(sorted.row_count > 0);

        let keyset_table = "wide_rows".to_owned();
        engine
            .invalidate_explorer(&profile_id)
            .expect("schema memo should be cleared again");
        engine
            .write_cached_schema(&profile_id, &database, &keyset_table, &stale, None, &[])
            .expect("stale schema should cache again");
        let keyset = engine
            .browse_keyset_page_in_session(
                "stale-keyset-tab".to_owned(),
                profile_id.clone(),
                database.clone(),
                keyset_table,
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
                false,
                None,
            )
            .expect("keyset fresh-state retry should recover");
        assert!(keyset.next_primary_key.is_some());

        // A table that really is missing keeps the retry failure typed instead
        // of deleting the last good cached schema.
        let ghost = "mydbms_ghost_table".to_owned();
        engine
            .write_cached_schema(&profile_id, &database, &ghost, &stale, None, &[])
            .expect("ghost schema should cache");
        assert!(engine
            .browse_page(
                profile_id.clone(),
                database.clone(),
                ghost.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
            )
            .is_err());

        // Pre-fill each session cache with a nearly full synthetic entry so the
        // next successful fetch reports one eviction through diagnostics.
        let fill = |session: &str, extra_sorts: Vec<TableSortInput>| {
            let key = session_key_parts(session, &profile_id, &database, "composite_pk");
            let mut cache = engine
                .table_sessions
                .lock()
                .expect("table session cache should unlock");
            if extra_sorts.is_empty() {
                cache.insert_with_estimated_bytes(
                    key,
                    browse_input(0, BrowsePageSize::TwentyFive),
                    Arc::new(fixture_page(1)),
                    TABLE_SESSION_CACHE_MAX_BYTES - 1,
                );
            } else {
                cache.insert_with_estimated_bytes_and_sorts(
                    key,
                    browse_input(0, BrowsePageSize::TwentyFive),
                    extra_sorts,
                    Arc::new(fixture_page(1)),
                    TABLE_SESSION_CACHE_MAX_BYTES - 1,
                );
            }
        };
        fill("evict-offset", Vec::new());
        engine
            .browse_page_in_session(
                "evict-offset".to_owned(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                true,
                None,
            )
            .expect("offset page should fetch after eviction");
        fill("evict-sorted", vec![sort("external_id", false)]);
        engine
            .browse_page_in_session_with_sorts(
                "evict-sorted".to_owned(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                vec![sort("external_id", false)],
                true,
                None,
            )
            .expect("sorted page should fetch after eviction");
        fill("evict-keyset", Vec::new());
        engine
            .browse_keyset_page_in_session(
                "evict-keyset".to_owned(),
                profile_id.clone(),
                database.clone(),
                table.clone(),
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
                true,
                None,
            )
            .expect("keyset page should fetch after eviction");

        // The second identical request is served from the retained snapshot.
        engine
            .browse_page_in_session(
                "evict-offset".to_owned(),
                profile_id,
                database,
                table,
                browse_input(0, BrowsePageSize::TwentyFive),
                false,
                None,
            )
            .expect("cached page should be restored");
    }

    #[test]
    fn filter_operator_boundary_mappings_cover_every_variant() {
        let operators = [
            TableFilterOperator::Contains,
            TableFilterOperator::DoesNotContain,
            TableFilterOperator::StartsWith,
            TableFilterOperator::DoesNotStartWith,
            TableFilterOperator::EndsWith,
            TableFilterOperator::DoesNotEndWith,
            TableFilterOperator::MatchesRegex,
            TableFilterOperator::DoesNotMatchRegex,
            TableFilterOperator::Equal,
            TableFilterOperator::NotEqual,
            TableFilterOperator::In,
            TableFilterOperator::NotIn,
            TableFilterOperator::GreaterThan,
            TableFilterOperator::GreaterOrEqual,
            TableFilterOperator::LessThan,
            TableFilterOperator::LessOrEqual,
            TableFilterOperator::Between,
            TableFilterOperator::NotBetween,
            TableFilterOperator::IsEmpty,
            TableFilterOperator::IsNotEmpty,
            TableFilterOperator::IsTrue,
            TableFilterOperator::IsFalse,
            TableFilterOperator::JsonContains,
            TableFilterOperator::JsonDoesNotContain,
            TableFilterOperator::HasJsonPath,
            TableFilterOperator::DoesNotHaveJsonPath,
            TableFilterOperator::IsNull,
            TableFilterOperator::IsNotNull,
        ];
        for operator in operators {
            assert_eq!(
                super::filter_operator_record(table_filter_operator(operator)),
                operator
            );
            assert_eq!(
                super::filter_operator_name(operator),
                format!("{operator:?}")
            );
        }
        assert_eq!(browse_page_size_value(BrowsePageSize::OneHundred), 100);
    }

    #[test]
    fn stable_error_categories_cover_all_error_and_connector_branches() {
        let cases = [
            (ExplorerError::InvalidProfile, "invalid_profile"),
            (ExplorerError::ProfileNotFound, "profile_not_found"),
            (ExplorerError::Persistence, "persistence"),
            (ExplorerError::Connection, "connection"),
            (ExplorerError::Explorer, "explorer"),
            (ExplorerError::OperationTimedOut, "timeout"),
            (ExplorerError::Initialization, "initialization"),
            (ExplorerError::ReadOnly, "read_only"),
            (ExplorerError::InvalidCellUpdate, "invalid_cell_update"),
            (ExplorerError::InvalidRowDelete, "invalid_row_delete"),
            (ExplorerError::InvalidQuery, "invalid_query"),
            (ExplorerError::QueryDecode, "query_decode"),
            (ExplorerError::RowCountMismatch, "row_count_mismatch"),
            (
                ExplorerError::InvalidConnectionTimeout,
                "invalid_connection_timeout",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(explorer_error_kind(&error), expected);
        }

        let timed_out = ConnectorError::OperationTimedOut { operation: "query" };
        let connection_failed = ConnectorError::ConnectionFailed { operation: "query" };
        let other = ConnectorError::UnsupportedOperation { operation: "query" };
        assert!(matches!(
            super::map_query_error(&timed_out),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_query_error(&connection_failed),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_export_error(&timed_out),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_export_error(&connection_failed),
            ExplorerError::Connection
        ));
        assert!(matches!(
            super::map_query_error(&other),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_export_error(&other),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_row_delete_error(&other),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_cell_update_error(&other),
            ExplorerError::Explorer
        ));
        assert!(matches!(
            super::map_connection_error(&timed_out),
            ExplorerError::OperationTimedOut
        ));
        assert!(matches!(
            super::map_connection_error(&connection_failed),
            ExplorerError::Connection
        ));
    }

    #[test]
    fn diagnostics_signals_preserve_timeout_and_cache_states() {
        use super::{DiagnosticsEventCacheState, DiagnosticsEventOutcome};
        use my_dbms_connectors::diagnostics::DiagnosticCacheState;

        let recorder = DiagnosticsRecorder::new();
        recorder.set_enabled(true);
        recorder.record_signal(
            "cache",
            Some("tenant_a"),
            Some("orders"),
            DiagnosticOutcome::Timeout,
            DiagnosticDetails {
                cache_state: Some(DiagnosticCacheState::Hit),
                ..DiagnosticDetails::default()
            },
        );
        recorder.record_signal(
            "cache",
            None,
            None,
            DiagnosticOutcome::Error,
            DiagnosticDetails {
                cache_state: Some(DiagnosticCacheState::Eviction),
                ..DiagnosticDetails::default()
            },
        );
        let record = super::diagnostics_snapshot_record(recorder.snapshot(10));
        assert_eq!(record.events.len(), 2);
        assert_eq!(record.events[0].outcome, DiagnosticsEventOutcome::Timeout);
        assert_eq!(
            record.events[0].cache_state,
            Some(DiagnosticsEventCacheState::Hit)
        );
        assert_eq!(
            record.events[1].cache_state,
            Some(DiagnosticsEventCacheState::Eviction)
        );
    }

    #[test]
    fn guarded_conflict_preserves_loaded_server_and_mine_values() {
        let outcome = super::GuardedCellWriteOutcome::from(
            my_dbms_connectors::GuardedCellUpdateOutcome::Conflict {
                loaded: Some("loaded".to_owned()),
                server: Some("server".to_owned()),
                mine: Some("mine".to_owned()),
            },
        );
        assert_eq!(
            outcome,
            super::GuardedCellWriteOutcome::Conflict {
                loaded: Some("loaded".to_owned()),
                server: Some("server".to_owned()),
                mine: Some("mine".to_owned()),
            }
        );
    }

    #[test]
    fn json_escaping_and_truncation_cover_boundary_characters() {
        let mut summary = String::new();
        super::push_escaped_json(&mut summary, "quote\" slash\\ tab\t emoji🚀");
        assert_eq!(summary, "quote\\\" slash\\\\ tab\\u0009 emoji🚀");
        assert_eq!(truncate_to("abcdef", 3), "abc");
        assert_eq!(truncate_to("a🚀b", 2), "a");
        let mut event = UsageEvent::minimal(0, UsageEventKind::QueryRun);
        event.profile_name = Some("p".repeat(300));
        event.sql_text = Some("x".repeat(9000));
        super::sanitize_usage_event(&mut event);
        assert_eq!(event.profile_name.as_deref().map(str::len), Some(256));
        assert_eq!(event.sql_text.as_deref().map(str::len), Some(8192));
        assert_eq!(
            super::keyset_domain_cursor(Some(&keyset_cursor("7")))
                .map(|values| values[0].value.clone()),
            Some("7".to_owned())
        );
        assert_eq!(super::keyset_domain_cursor(None), None);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn navigation_preferences_and_guards_cover_success_and_failure_paths() {
        let (_directory, engine) = open_usage_engine();
        assert!(matches!(
            ExplorerEngine::open(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
        let profile = engine
            .save_profile(input("secret-not-logged"))
            .expect("profile saves");
        let profile_id = profile.id;

        engine
            .record_recent_database(profile_id.clone(), "tenant_a".to_owned())
            .expect("recent database records");
        assert!(engine
            .recent_databases(profile_id.clone())
            .expect("recent databases load")
            .contains(&"tenant_a".to_owned()));
        engine
            .record_recent_quick_connect(
                profile_id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
            )
            .expect("quick connect records");
        assert_eq!(
            engine
                .recent_quick_connects()
                .expect("quick connects load")
                .len(),
            1
        );
        engine
            .record_recent_visited_table(
                profile_id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
            )
            .expect("visited table records");
        assert_eq!(
            engine
                .recent_visited_tables()
                .expect("visited tables load")
                .len(),
            1
        );
        let preference = TableBrowsePreferenceRecord {
            filters: vec![TableFilterInput {
                column: "id".to_owned(),
                operator: TableFilterOperator::IsNull,
                value: None,
                second_value: None,
            }],
            sort: Some(TableSortInput {
                column: "id".to_owned(),
                direction: TableSortDirection::Ascending,
            }),
        };
        engine
            .save_table_browse_preference(
                profile_id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
                preference,
            )
            .expect("preference saves");
        let loaded = engine
            .read_table_browse_preference(
                profile_id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
            )
            .expect("preference loads")
            .expect("saved preference exists");
        assert_eq!(loaded.filters[0].operator, TableFilterOperator::IsNull);
        assert_eq!(loaded.sort.expect("sort saved").column, "id");
        engine
            .cleanup_usage_events()
            .expect("usage cleanup should succeed");

        let ghost = "ghost-profile".to_owned();
        assert!(matches!(
            engine.delete_profile(String::new()),
            Err(ExplorerError::InvalidProfile)
        ));
        assert!(matches!(
            engine.test_profile(ghost.clone()),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.search_databases(ghost.clone(), None),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.search_database_catalog(ghost.clone(), None, false),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.resolve_database(ghost.clone(), "tenant_a".to_owned()),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.recent_databases(ghost.clone()),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.record_recent_database(ghost.clone(), "tenant_a".to_owned()),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.recent_quick_connects(),
            Ok(ref records) if records.len() == 1
        ));
        assert!(matches!(
            engine.record_recent_quick_connect(
                ghost.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned()
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.record_recent_visited_table(
                ghost.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned()
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.read_table_browse_preference(
                ghost.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned()
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
        assert!(matches!(
            engine.save_table_browse_preference(
                ghost,
                "tenant_a".to_owned(),
                "orders".to_owned(),
                TableBrowsePreferenceRecord {
                    filters: Vec::new(),
                    sort: None,
                }
            ),
            Err(ExplorerError::ProfileNotFound)
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn exported_session_methods_validate_the_session_before_any_database_work() {
        let (_directory, engine) = open_usage_engine();
        let blank = String::new();
        let database = "tenant_a".to_owned();
        let table = "orders".to_owned();
        let update = CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: Vec::new(),
            new_value: None,
        };
        let delete = RowDeleteInput { rows: Vec::new() };
        for result in [
            engine
                .browse_page_in_session(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    browse_input(0, BrowsePageSize::TwentyFive),
                    false,
                    None,
                )
                .map(|_| ()),
            engine
                .browse_page_in_session_with_sorts(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    browse_input(0, BrowsePageSize::TwentyFive),
                    Vec::new(),
                    false,
                    None,
                )
                .map(|_| ()),
            engine
                .restore_table_session(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                )
                .map(|_| ()),
            engine
                .probe_table_session(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    browse_input(0, BrowsePageSize::TwentyFive),
                )
                .map(|_| ()),
            engine.update_cell(
                blank.clone(),
                blank.clone(),
                database.clone(),
                table.clone(),
                update.clone(),
            ),
            engine
                .read_cell(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    CellReadInput {
                        target_column: "status".to_owned(),
                        primary_key_values: Vec::new(),
                    },
                )
                .map(|_| ()),
            engine
                .delete_rows(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    delete.clone(),
                )
                .map(|_| ()),
            engine
                .preview_cell_update(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    update.clone(),
                )
                .map(|_| ()),
            engine
                .preview_row_delete(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    delete,
                )
                .map(|_| ()),
            engine
                .update_cell_guarded(
                    blank.clone(),
                    blank.clone(),
                    database.clone(),
                    table.clone(),
                    update,
                    None,
                    false,
                )
                .map(|_| ()),
            engine
                .browse_keyset_page_in_session(
                    blank.clone(),
                    blank,
                    database,
                    table,
                    browse_input(0, BrowsePageSize::TwentyFive),
                    None,
                    false,
                    None,
                )
                .map(|_| ()),
        ] {
            assert!(matches!(result, Err(ExplorerError::InvalidProfile)));
        }
    }

    #[test]
    fn corrupt_state_and_completion_memo_bounds_are_handled() {
        let directory = tempfile::tempdir().expect("temporary state directory");
        let state_path = directory.path().join("corrupt.sqlite");
        std::fs::write(&state_path, b"not a sqlite database").expect("corrupt file writes");
        assert!(matches!(
            ExplorerEngine::open(state_path.to_string_lossy().into_owned()),
            Err(ExplorerError::Persistence)
        ));

        let (_directory, engine) = open_usage_engine();
        engine.save_profile(input("pw")).expect("profile saves");
        engine
            .write_cached_table_catalog("profile-a", "tenant_a", &[], false)
            .expect("empty table catalog caches");
        for index in 0..=super::COMPLETION_MEMO_MAX_ENTRIES {
            engine
                .complete_sql(
                    "profile-a".to_owned(),
                    "tenant_a".to_owned(),
                    format!("SELECT {index}"),
                    0,
                    None,
                )
                .expect("completion should succeed without a catalog");
        }
    }

    #[test]
    fn cache_removal_helpers_drop_only_matching_entries() {
        let mut memo = super::SchemaMemo::default();
        let key = (
            "profile".to_owned(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        memo.primary_keys
            .insert(key.clone(), Arc::new(vec!["id".to_owned()]));
        memo.primary_key_versions.insert(key.clone(), 1);
        memo.foreign_keys.insert(key.clone(), Arc::new(Vec::new()));
        memo.foreign_key_versions.insert(key.clone(), 1);
        memo.retain_database("profile", "tenant_a");
        assert!(memo.primary_keys.is_empty());
        assert!(memo.foreign_keys.is_empty());

        let mut sessions = TableSessionCache::default();
        for (session, table) in [("a", "orders"), ("b", "orders"), ("c", "other")] {
            sessions.insert(
                session_key_parts(session, "profile", "tenant_a", table),
                bare_browse_input(0),
                Arc::new(fixture_page(1)),
            );
        }
        sessions.remove_session("a");
        sessions.remove_table("profile", "tenant_a", "orders");
        assert_eq!(sessions.entries.len(), 1);
        sessions.remove_database("profile", "tenant_a");
        assert!(sessions.entries.is_empty());

        let mut sessions = TableSessionCache::default();
        sessions.insert(
            session_key_parts("a", "profile", "tenant_a", "orders"),
            bare_browse_input(0),
            Arc::new(fixture_page(1)),
        );
        sessions.remove_profile("profile");
        assert!(sessions.entries.is_empty());

        let null_page = TablePageRecord {
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Null,
                null_bitmap: vec![1],
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            ..fixture_page(1)
        };
        assert!(
            estimate_table_session_bytes(&plain_key("null"), &bare_browse_input(0), &null_page) > 0
        );
    }

    #[test]
    fn poisoned_internal_locks_return_initialization_or_persistence_errors() {
        let poison = |field: &str| {
            let (_directory, engine) = open_usage_engine();
            match field {
                "store" => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine.store.lock().expect("store lock");
                        panic!("poison store");
                    }));
                }
                "explorers" => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine.explorers.lock().expect("explorers lock");
                        panic!("poison explorers");
                    }));
                }
                "table_sessions" => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine.table_sessions.lock().expect("sessions lock");
                        panic!("poison sessions");
                    }));
                }
                "schema_memo" => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine.schema_memo.lock().expect("schema memo lock");
                        panic!("poison schema memo");
                    }));
                }
                "completion_memo" => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine.completion_memo.lock().expect("completion memo lock");
                        panic!("poison completion memo");
                    }));
                }
                "query_runs" => {
                    engine.save_profile(input("")).expect("profile saves");
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = engine
                            .query_run_connection_ids
                            .lock()
                            .expect("query run lock");
                        panic!("poison query runs");
                    }));
                }
                _ => panic!("unknown lock field"),
            }
            engine
        };

        assert!(matches!(
            poison("store").list_profiles(),
            Err(ExplorerError::Persistence)
        ));
        assert!(matches!(
            poison("explorers").explorer_for_profile("profile"),
            Err(ExplorerError::Initialization)
        ));
        assert!(matches!(
            poison("table_sessions").restore_table_session(
                "tab".to_owned(),
                "profile".to_owned(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
            ),
            Err(ExplorerError::Initialization)
        ));
        assert!(matches!(
            poison("schema_memo").ensure_foreign_keys("profile", "tenant_a", "orders"),
            Err(ExplorerError::Initialization)
        ));
        assert!(matches!(
            poison("completion_memo").complete_sql(
                "profile".to_owned(),
                "tenant_a".to_owned(),
                "SELECT 1".to_owned(),
                0,
                None,
            ),
            Err(ExplorerError::Initialization)
        ));
        assert!(matches!(
            poison("query_runs").mysql_connection_id_for_run("profile-a".to_owned(), 7),
            Err(ExplorerError::Initialization)
        ));
    }

    #[test]
    fn all_connector_errors_map_to_stable_lowercase_categories() {
        let errors = || {
            [
                ConnectorError::InvalidIdentifier { kind: "column" },
                ConnectorError::BoundExceeded {
                    kind: "rows",
                    maximum: 100,
                },
                ConnectorError::InvalidBrowseRequest,
                ConnectorError::DatabaseOperation { operation: "query" },
                ConnectorError::ConnectionFailed { operation: "query" },
                ConnectorError::OperationTimedOut { operation: "query" },
                ConnectorError::TableHasNoColumns,
                ConnectorError::ReadOnly,
                ConnectorError::InvalidCellUpdate,
                ConnectorError::InvalidRowDelete,
                ConnectorError::TableHasNoPrimaryKey,
                ConnectorError::CellDecode,
                ConnectorError::InvalidQuery,
                ConnectorError::UnsupportedOperation { operation: "query" },
                ConnectorError::RowCountMismatch {
                    expected: 1,
                    actual: 2,
                },
            ]
        };
        for error in errors() {
            for mapped in [
                super::map_connector_error(&error),
                super::map_query_error(&error),
                super::map_export_error(&error),
                super::map_cell_update_error(&error),
                super::map_row_delete_error(&error),
                super::map_connection_error(&error),
            ] {
                let category = explorer_error_kind(&mapped);
                assert!(category
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_'));
            }
        }
        assert!(super::is_retryable_browse_error(
            &ConnectorError::DatabaseOperation { operation: "fetch" }
        ));
    }

    #[test]
    fn write_invalidation_and_catalog_rank_use_stable_decisions() {
        assert_eq!(
            plan_write_invalidation("SELECT * FROM orders"),
            WriteInvalidation::NotAWrite
        );
        assert_eq!(
            plan_write_invalidation("UPDATE orders SET status = 'x'"),
            WriteInvalidation::Tables(vec!["orders".to_owned()])
        );
        assert_eq!(
            plan_write_invalidation("CALL refresh_all()"),
            WriteInvalidation::WholeDatabase
        );
        assert_eq!(
            plan_failed_statement_metadata_invalidation("SELECT 1"),
            WriteInvalidation::NotAWrite
        );
        assert_eq!(
            plan_failed_statement_metadata_invalidation("ALTER TABLE orders ADD COLUMN x INT"),
            WriteInvalidation::Tables(vec!["orders".to_owned()])
        );

        let catalog = CachedDatabaseCatalog {
            databases: vec!["tenant_alpha".to_owned(), "alpha_tenant".to_owned()],
            has_more: false,
        };
        assert_eq!(
            super::filter_database_catalog(&catalog, Some("tenant")),
            super::DatabaseCatalogRecord {
                databases: vec!["tenant_alpha".to_owned(), "alpha_tenant".to_owned()],
                has_more: false,
            }
        );
        assert_eq!(
            super::catalog_search_rank("tenant_alpha", &["tenant", "alpha"], "tenant"),
            Some(0)
        );
        assert_eq!(
            super::catalog_search_rank("alpha_tenant", &["tenant", "alpha"], "tenant"),
            None
        );
        assert_eq!(
            super::catalog_search_rank("tenant", &["missing"], "tenant"),
            None
        );
    }

    #[test]
    fn cache_fallback_branches_keep_bounded_state_on_degenerate_inputs() {
        let key = (
            "profile".to_owned(),
            "tenant_a".to_owned(),
            "orders".to_owned(),
        );
        let session_key = session_key_parts("tab", "profile", "tenant_a", "orders");
        let mut memo = super::SchemaMemo::default();
        for index in 0..SCHEMA_MEMO_MAX_ENTRIES {
            memo.entries.insert(
                (
                    format!("p{index}"),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                ),
                Arc::new(fixture_columns()),
            );
        }
        assert!(!memo.evict_if_full());
        memo.data_version = 1;
        memo.primary_keys
            .insert(key.clone(), Arc::new(vec!["id".to_owned()]));
        memo.foreign_keys.insert(key.clone(), Arc::new(Vec::new()));
        assert!(memo.sync_version(2));

        let mut catalogs = super::TableCatalogMemo::default();
        for index in 0..TABLE_CATALOG_MEMO_MAX_ENTRIES {
            catalogs.entries.insert(
                (format!("p{index}"), "tenant_a".to_owned()),
                Arc::new(catalog_tables(&["orders"])),
            );
        }
        assert!(!catalogs.insert(
            &("profile".to_owned(), "tenant_a".to_owned()),
            Arc::new(catalog_tables(&["x"])),
            1
        ));

        let mut sessions = TableSessionCache::default();
        assert_eq!(
            sessions.insert_with_estimated_bytes(
                session_key.clone(),
                bare_browse_input(0),
                Arc::new(fixture_page(1)),
                TABLE_SESSION_CACHE_MAX_BYTES + 1,
            ),
            0
        );
        assert_eq!(
            sessions.insert_with_cursor(
                session_key,
                bare_browse_input(0),
                None,
                None,
                Arc::new(fixture_page(1)),
            ),
            0
        );

        let (_directory, engine) = open_usage_engine();
        assert!(engine
            .invalidate_failed_ddl_metadata("profile", "tenant_a", &WriteInvalidation::NotAWrite)
            .is_ok());
        let event = UsageEvent::minimal(0, UsageEventKind::QueryRun);
        assert!(engine.cached_sort_indexed(&event, "profile").is_none());
        let export = super::TableExportPageRecord {
            columns: Some(Vec::new()),
            column_chunks: Vec::new(),
            page_size: 25,
            has_more: false,
            next_primary_key: None,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 1,
            schema_generation: 7,
        };
        assert!(super::export_page_for_known_schema(export, Some(7))
            .columns
            .is_none());
    }

    #[test]
    fn d1_previews_and_snapshot_fallback_do_not_require_wrangler() {
        let (_directory, engine) = open_usage_engine();
        let saved = engine
            .save_profile(d1_input(Some("shop1-prod")))
            .expect("D1 profile saves");
        let profile_id = saved.id;
        engine
            .write_cached_schema(
                &profile_id,
                "shop1-prod",
                "shops",
                &fixture_columns(),
                None,
                &[],
            )
            .expect("D1 schema should cache");
        let key = (
            profile_id.clone(),
            "shop1-prod".to_owned(),
            "shops".to_owned(),
        );
        engine
            .remember_primary_keys(&key, Arc::new(vec!["id".to_owned()]))
            .expect("primary key should memoize");
        let update = CellUpdateInput {
            target_column: "status".to_owned(),
            primary_key_values: vec![PrimaryKeyValueInput {
                column: "id".to_owned(),
                value: "1".to_owned(),
            }],
            new_value: Some("D1 preview".to_owned()),
        };
        let sql = engine
            .preview_cell_update(
                "d1-tab".to_owned(),
                profile_id.clone(),
                "shop1-prod".to_owned(),
                "shops".to_owned(),
                update,
            )
            .expect("D1 update preview should render without wrangler");
        assert!(sql.contains("UPDATE"));
        let delete = RowDeleteInput {
            rows: vec![RowDeleteRowInput {
                primary_key_values: vec![PrimaryKeyValueInput {
                    column: "id".to_owned(),
                    value: "1".to_owned(),
                }],
            }],
        };
        assert_eq!(
            engine
                .preview_row_delete(
                    "d1-tab".to_owned(),
                    profile_id.clone(),
                    "shop1-prod".to_owned(),
                    "shops".to_owned(),
                    delete,
                )
                .expect("D1 delete preview should render without wrangler")
                .len(),
            1
        );
        assert!(engine
            .begin_export_snapshot(profile_id)
            .expect("D1 snapshot request should not fail")
            .is_none());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn telemetry_field_expressions_run_when_a_subscriber_is_installed() {
        tracing::subscriber::with_default(tracing_subscriber::registry(), || {
            assert!(matches!(
                ExplorerEngine::open("/definitely/missing/mydbms/state.sqlite".to_owned()),
                Err(ExplorerError::Persistence)
            ));
            assert!(matches!(
                ExplorerEngine::open(String::new()),
                Err(ExplorerError::InvalidProfile)
            ));
            let (_directory, engine) = open_usage_engine();
            let saved = engine.save_profile(input("pw")).expect("profile saves");
            let profile_id = saved.id;
            engine
                .record_recent_database(profile_id.clone(), "tenant_a".to_owned())
                .expect("recent database records");
            assert_eq!(
                engine
                    .recent_databases(profile_id.clone())
                    .expect("recent databases load")
                    .len(),
                1
            );
            engine
                .record_recent_quick_connect(
                    profile_id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                )
                .expect("quick connect records");
            assert_eq!(
                engine
                    .recent_quick_connects()
                    .expect("quick connects")
                    .len(),
                1
            );
            engine
                .record_recent_visited_table(
                    profile_id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                )
                .expect("visited table records");
            assert_eq!(
                engine
                    .recent_visited_tables()
                    .expect("visited tables")
                    .len(),
                1
            );
            let preference = TableBrowsePreferenceRecord {
                filters: Vec::new(),
                sort: None,
            };
            engine
                .save_table_browse_preference(
                    profile_id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    preference,
                )
                .expect("preference saves");
            assert!(engine
                .read_table_browse_preference(
                    profile_id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                )
                .expect("preference reads")
                .is_some());
            assert!(engine
                .search_database_catalog(profile_id.clone(), None, false)
                .is_err());
            assert!(engine
                .table_catalog(profile_id.clone(), "tenant_a".to_owned(), false)
                .is_err());
            assert!(engine.test_profile("ghost".to_owned()).is_err());
            assert!(engine
                .browse_page(
                    "ghost".to_owned(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    browse_input(0, BrowsePageSize::TwentyFive),
                    None,
                )
                .is_err());
            assert!(test_draft_connection(input("pw")).is_err());
            assert!(engine
                .complete_sql(
                    String::new(),
                    "tenant_a".to_owned(),
                    "SELECT".to_owned(),
                    0,
                    None
                )
                .is_err());
            engine.cleanup_usage_events().expect("cleanup succeeds");
            engine.flush_usage_buffer();
            let now = std::time::Instant::now();
            let catalog = super::DatabaseCatalogRecord {
                databases: vec!["tenant_a".to_owned()],
                has_more: false,
            };
            super::log_database_catalog_result(&Ok(catalog), now);
            super::log_database_catalog_result(&Err(ExplorerError::Explorer), now);
            let tables = super::TableCatalogRecord {
                tables: vec!["orders".to_owned()],
                has_more: false,
            };
            super::log_table_catalog_result(&Ok(tables), now);
            super::log_table_catalog_result(&Err(ExplorerError::Explorer), now);
            super::log_table_page_result(&Ok(fixture_page(1)), now);
            super::log_table_page_result(&Err(ExplorerError::Explorer), now);
            super::log_connection_test_result(&Ok(()), now, "draft");
            super::log_connection_test_result(&Err(ExplorerError::Connection), now, "saved");
        });
    }

    #[test]
    fn unreachable_profiles_keep_connection_failures_typed() {
        let (_directory, engine) = open_usage_engine();
        engine
            .write_connect_timeout_secs(1)
            .expect("connect timeout should save");
        let mut bad = input("unused");
        bad.host = "127.0.0.1".to_owned();
        bad.port = 1;
        bad.tls_mode = ProfileTlsMode::Disabled;

        let draft = test_draft_connection(bad.clone());
        assert!(
            draft.is_err(),
            "draft connection to a closed port must fail"
        );
        assert!(engine.test_connection(bad.clone()).is_err());
        let profile_id = engine
            .save_profile(bad)
            .expect("unreachable profile saves")
            .id;
        assert!(engine.test_profile(profile_id.clone()).is_err());
        assert!(engine
            .search_database_catalog(profile_id.clone(), None, true)
            .is_err());
        assert!(engine
            .browse_page(
                profile_id,
                "tenant_a".to_owned(),
                "orders".to_owned(),
                browse_input(0, BrowsePageSize::TwentyFive),
                None,
            )
            .is_err());
    }

    #[test]
    fn read_only_profiles_reject_every_write_before_connecting() {
        let (_directory, engine) = open_usage_engine();
        let saved = engine.save_profile(input("unused")).expect("profile saves");
        let update = CellUpdateInput {
            target_column: "note".to_owned(),
            primary_key_values: Vec::new(),
            new_value: Some("x".to_owned()),
        };
        let delete = RowDeleteInput { rows: Vec::new() };
        for result in [
            engine.update_cell(
                "tab".to_owned(),
                saved.id.clone(),
                "tenant_a".to_owned(),
                "orders".to_owned(),
                update.clone(),
            ),
            engine
                .delete_rows(
                    "tab".to_owned(),
                    saved.id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    delete.clone(),
                )
                .map(|_| ()),
            engine
                .preview_cell_update(
                    "tab".to_owned(),
                    saved.id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    update.clone(),
                )
                .map(|_| ()),
            engine
                .preview_row_delete(
                    "tab".to_owned(),
                    saved.id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    delete,
                )
                .map(|_| ()),
            engine
                .update_cell_guarded(
                    "tab".to_owned(),
                    saved.id.clone(),
                    "tenant_a".to_owned(),
                    "orders".to_owned(),
                    update,
                    None,
                    false,
                )
                .map(|_| ()),
        ] {
            assert!(matches!(result, Err(ExplorerError::ReadOnly)));
        }
    }

    #[test]
    fn schema_and_catalog_memos_evict_only_the_least_recently_used_entry() {
        let mut memo = super::SchemaMemo {
            data_version: 7,
            ..Default::default()
        };
        for index in 0..SCHEMA_MEMO_MAX_ENTRIES {
            let key = (format!("p{index}"), "tenant_a".to_owned(), "t".to_owned());
            memo.insert_columns(&key, Arc::new(fixture_columns()), 7);
        }
        for index in 0..SCHEMA_MEMO_MAX_ENTRIES {
            let key = (format!("pk{index}"), "tenant_a".to_owned(), "t".to_owned());
            memo.insert_primary_keys(&key, Arc::new(vec!["id".to_owned()]), 7);
        }
        for index in 0..SCHEMA_MEMO_MAX_ENTRIES {
            let key = (format!("fk{index}"), "tenant_a".to_owned(), "t".to_owned());
            memo.insert_foreign_keys(
                &key,
                Arc::new(vec![ForeignKeyDescription {
                    column: "id".to_owned(),
                    referenced_table: "parent".to_owned(),
                    referenced_column: "id".to_owned(),
                }]),
                7,
            );
        }
        assert!(memo.sync_version(8));
        assert!(memo.entries.is_empty());
        assert!(memo.primary_keys.is_empty());
        assert!(memo.foreign_keys.is_empty());
        assert!(memo.usage.is_empty());

        let mut catalogs = super::TableCatalogMemo {
            data_version: 3,
            ..Default::default()
        };
        for index in 0..TABLE_CATALOG_MEMO_MAX_ENTRIES {
            let key = (format!("p{index}"), "tenant_a".to_owned());
            catalogs.insert(&key, Arc::new(catalog_tables(&["orders"])), 3);
        }
        assert!(catalogs.sync_version(4));

        let mut sessions = TableSessionCache::default();
        for session in ["a", "b", "c"] {
            sessions.insert(
                session_key_parts(session, "profile", "tenant_a", "orders"),
                bare_browse_input(0),
                Arc::new(fixture_page(1)),
            );
        }
        sessions.remove_tables("profile", "tenant_a", &["orders".to_owned()]);
        assert!(sessions.entries.is_empty());
    }

    #[test]
    fn binary_and_null_chunks_keep_their_bounded_byte_estimate() {
        let chunks = column_chunks(vec![vec![
            my_dbms_connectors::TableCellValue::Null,
            my_dbms_connectors::TableCellValue::Text {
                value: "x".to_owned(),
                truncated: false,
            },
        ]]);
        assert_eq!(chunks[0].kind, ColumnKind::Null);
        let page = TablePageRecord {
            columns: None,
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Bytes,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: vec![vec![0_u8; 32]],
                truncated_bitmap: Vec::new(),
            }],
            ..fixture_page(1)
        };
        let key = plain_key("binary");
        let bytes = estimate_table_session_bytes(&key, &bare_browse_input(0), &page);
        assert!(bytes > 32);
    }

    #[test]
    fn requeue_stores_the_newest_events_when_the_buffer_is_full() {
        let (_directory, engine) = open_usage_engine();
        for _ in 0..MAX_USAGE_BUFFER_EVENTS {
            engine.buffer_usage(BufferedUsageEvent {
                event: UsageEvent::minimal(0, UsageEventKind::QueryRun),
                profile_id: None,
            });
        }
        engine.requeue_usage_events(
            vec![BufferedUsageEvent {
                event: UsageEvent::minimal(0, UsageEventKind::QueryRun),
                profile_id: None,
            }],
            1,
            "persistence",
        );
        assert_eq!(usage_buffer_len(&engine), MAX_USAGE_BUFFER_EVENTS);
        assert_eq!(engine.usage_dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_poisoned_store_requeues_the_pending_usage_batch() {
        let (_directory, engine) = open_usage_engine();
        engine.buffer_usage(BufferedUsageEvent {
            event: UsageEvent::minimal(0, UsageEventKind::QueryRun),
            profile_id: None,
        });
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = engine
                .store
                .lock()
                .expect("store should lock before poisoning");
            panic!("forced store poisoning");
        }));
        assert!(poisoned.is_err());
        engine.flush_usage_buffer();
        assert_eq!(engine.usage_flush_failures.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn usage_buffer_bounds_and_requeue_failure_counters() {
        let (_directory, engine) = open_usage_engine();
        for _ in 0..=MAX_USAGE_BUFFER_EVENTS {
            engine.buffer_usage(BufferedUsageEvent {
                event: UsageEvent::minimal(0, UsageEventKind::QueryRun),
                profile_id: None,
            });
        }
        assert_eq!(usage_buffer_len(&engine), MAX_USAGE_BUFFER_EVENTS);
        assert_eq!(
            engine.usage_dropped.load(Ordering::Relaxed),
            1,
            "the oldest event is counted once the bounded buffer overflows"
        );
        engine
            .usage_buffer
            .lock()
            .expect("usage buffer should unlock")
            .clear();

        let pending = || {
            vec![BufferedUsageEvent {
                event: UsageEvent::minimal(0, UsageEventKind::QueryRun),
                profile_id: None,
            }]
        };
        engine.requeue_usage_events(pending(), 1, "persistence");
        engine.requeue_usage_events(pending(), 1, "persistence");
        assert_eq!(engine.usage_flush_failures.load(Ordering::Relaxed), 2);
        engine.requeue_usage_events(pending(), 1, "persistence");
        assert_eq!(engine.usage_dropped.load(Ordering::Relaxed), 2);
        assert_eq!(engine.usage_flush_failures.load(Ordering::Relaxed), 3);
    }
}
