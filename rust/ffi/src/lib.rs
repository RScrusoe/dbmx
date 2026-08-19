//! Narrow, generated Rust-to-Swift boundary.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, Once},
    time::Instant,
};

use my_dbms_connectors::{
    ColumnDescription, ConnectorError, DatabaseExplorer, MySqlExplorer, TablePage, MAX_LIST_RESULTS,
};
use my_dbms_domain::{
    AccessMode, ConnectionConfig, FilterOperator, SortDirection, TableBrowseRequest, TableFilter,
    TableSort, TlsMode,
};
use my_dbms_persistence::{
    CleartextCredential, ConnectionProfile, ConnectionProfileId, CredentialProfileId,
    PersistentStore,
};
use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    layer::{Layer, SubscriberExt},
};

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "ffi";

const LOG_SUBSYSTEM: &str = "dev.mydbms.prototype";
const LOG_CATEGORY: &str = "rust-engine";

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
    engine_health_for_version(env!("CARGO_PKG_VERSION"))
}

/// Tests a draft connection without opening or modifying local application state.
///
/// This path is used for new profiles, including host/port-only tunnel profiles.
#[uniffi::export]
#[allow(clippy::missing_errors_doc, clippy::needless_pass_by_value)]
pub fn test_draft_connection(input: ConnectionProfileInput) -> Result<(), ExplorerError> {
    let profile = profile_from_input(&input)?;
    let config = ConnectionConfig {
        host: profile.host().to_owned(),
        port: profile.port(),
        username: profile.username().to_owned(),
        password: input.password,
        access_mode: profile.access_mode(),
        tls_mode: profile.tls_mode(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| ExplorerError::Initialization)?;
    runtime.block_on(async {
        let explorer = MySqlExplorer::connect(&config)
            .await
            .map_err(|error| map_connection_error(&error))?;
        explorer
            .test_connection()
            .await
            .map_err(|error| map_connection_error(&error))?;
        if let Some(database) = profile.default_database() {
            let resolved = explorer
                .resolve_database(database)
                .await
                .map_err(|error| map_connector_error(&error))?;
            if resolved.is_none() {
                return Err(ExplorerError::Explorer);
            }
        }
        Ok(())
    })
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
    Equal,
    NotEqual,
    GreaterThan,
    GreaterOrEqual,
    LessThan,
    LessOrEqual,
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

/// One bounded page for the table grid.
#[derive(Clone, Debug, Eq, PartialEq, uniffi::Record)]
pub struct TablePageRecord {
    pub columns: Vec<TableColumnRecord>,
    pub rows: Vec<Vec<Option<String>>>,
    pub offset: u64,
    pub page_size: u32,
    pub has_more: bool,
    pub connection_acquire_ms: u64,
    pub metadata_ms: u64,
    pub query_decode_ms: u64,
    pub pool_reused: bool,
    pub row_count: u32,
    pub column_count: u32,
    /// The sort actually applied: explicit, `default_sort` fallback, a
    /// detected heuristic timestamp sort, or `None`.
    pub effective_sort: Option<TableSortInput>,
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
}

/// Stateful native engine for the profile editor and read-only table explorer.
///
/// Every public method transfers a bounded snapshot. `SQLite` holds application
/// state only; catalog metadata and table pages are intentionally not persisted.
#[derive(uniffi::Object)]
pub struct ExplorerEngine {
    store: Mutex<PersistentStore>,
    explorers: Mutex<HashMap<String, MySqlExplorer>>,
    runtime: tokio::runtime::Runtime,
}

#[uniffi::export]
#[allow(clippy::missing_errors_doc, clippy::needless_pass_by_value)]
impl ExplorerEngine {
    /// Opens the private `SQLite` state store at `state_path`.
    #[uniffi::constructor]
    pub fn open(state_path: String) -> Result<Arc<Self>, ExplorerError> {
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
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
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
            })?;
        let engine = Arc::new(Self {
            store: Mutex::new(store),
            explorers: Mutex::new(HashMap::new()),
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
    }

    /// Lists the saved profiles without their credentials.
    pub fn list_profiles(&self) -> Result<Vec<ConnectionProfileRecord>, ExplorerError> {
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        store
            .connection_profiles()
            .list()
            .map_err(|_| ExplorerError::Persistence)
            .map(|profiles| profiles.iter().map(profile_record).collect())
    }

    /// Saves a profile and its cleartext local-prototype credential atomically.
    pub fn save_profile(
        &self,
        input: ConnectionProfileInput,
    ) -> Result<ConnectionProfileRecord, ExplorerError> {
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
        drop(store);
        self.invalidate_explorer(profile.id().as_str())?;
        Ok(profile_record(&profile))
    }

    /// Deletes a profile and its credential atomically.
    pub fn delete_profile(&self, profile_id: String) -> Result<bool, ExplorerError> {
        validate_profile_id(&profile_id)?;
        let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
        let deleted = store
            .connection_profiles()
            .delete(&ConnectionProfileId::new(&profile_id))
            .map_err(|_| ExplorerError::Persistence)?;
        drop(store);
        self.invalidate_explorer(&profile_id)?;
        Ok(deleted)
    }

    /// Tests a profile with a bounded `MySQL` connection operation.
    pub fn test_profile(&self, profile_id: String) -> Result<(), ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        let default_database = self.default_database_for_profile(&profile_id)?;
        self.runtime.block_on(async {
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
        })
    }

    /// Tests a draft profile without writing it to persistent state.
    pub fn test_connection(&self, input: ConnectionProfileInput) -> Result<(), ExplorerError> {
        let profile = profile_from_input(&input)?;
        let password = if input.replace_saved_password {
            input.password
        } else {
            let mut store = self.store.lock().map_err(|_| ExplorerError::Persistence)?;
            store
                .credentials()
                .read(&CredentialProfileId::new(&input.id))
                .map_err(|_| ExplorerError::Persistence)?
                .ok_or(ExplorerError::ProfileNotFound)?
                .credential()
                .expose()
                .to_owned()
        };
        let config = ConnectionConfig {
            host: profile.host().to_owned(),
            port: profile.port(),
            username: profile.username().to_owned(),
            password,
            access_mode: profile.access_mode(),
            tls_mode: profile.tls_mode(),
        };
        let default_database = profile.default_database().map(ToOwned::to_owned);
        self.runtime.block_on(async {
            let explorer = MySqlExplorer::connect(&config)
                .await
                .map_err(|error| map_connection_error(&error))?;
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
        })
    }

    /// Searches a bounded database catalog without persisting the result.
    pub fn search_databases(
        &self,
        profile_id: String,
        search: Option<String>,
    ) -> Result<Vec<String>, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        self.runtime.block_on(async {
            explorer
                .list_databases(search.as_deref(), MAX_LIST_RESULTS)
                .await
                .map(|page| page.items.into_iter().map(|name| name.0).collect())
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Searches a bounded database catalog and reports whether it was truncated.
    pub fn search_database_catalog(
        &self,
        profile_id: String,
        search: Option<String>,
    ) -> Result<DatabaseCatalogRecord, ExplorerError> {
        let started = Instant::now();
        tracing::info!(event = "database_catalog", phase = "start");
        let result = (|| {
            let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
            self.runtime.block_on(async {
                explorer
                    .list_databases(search.as_deref(), MAX_LIST_RESULTS)
                    .await
                    .map(|page| DatabaseCatalogRecord {
                        databases: page.items.into_iter().map(|name| name.0).collect(),
                        has_more: page.has_more,
                    })
                    .map_err(|error| map_connector_error(&error))
            })
        })();
        log_database_catalog_result(&result, started);
        result
    }

    /// Resolves one exact database independently of bounded catalog results.
    pub fn resolve_database(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<Option<String>, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        self.runtime.block_on(async {
            explorer
                .resolve_database(&database)
                .await
                .map(|resolved| resolved.map(|name| name.0))
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Lists the at-most-five durable, non-secret database selections for one
    /// saved profile. This is navigation preference only, never catalog data.
    pub fn recent_databases(&self, profile_id: String) -> Result<Vec<String>, ExplorerError> {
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
    }

    /// Lists a bounded table catalog without persisting the result.
    pub fn list_tables(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<Vec<String>, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        self.runtime.block_on(async {
            explorer
                .list_tables(&database)
                .await
                .map(|page| page.items.into_iter().map(|name| name.0).collect())
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Lists a bounded table catalog and reports whether it was truncated.
    pub fn table_catalog(
        &self,
        profile_id: String,
        database: String,
    ) -> Result<TableCatalogRecord, ExplorerError> {
        let started = Instant::now();
        tracing::info!(event = "table_catalog", phase = "start");
        let result = (|| {
            let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
            self.runtime.block_on(async {
                explorer
                    .list_tables(&database)
                    .await
                    .map(|page| TableCatalogRecord {
                        tables: page.items.into_iter().map(|name| name.0).collect(),
                        has_more: page.has_more,
                    })
                    .map_err(|error| map_connector_error(&error))
            })
        })();
        log_table_catalog_result(&result, started);
        result
    }

    /// Describes columns for one table without loading row data.
    pub fn describe_table(
        &self,
        profile_id: String,
        database: String,
        table: String,
    ) -> Result<Vec<TableColumnRecord>, ExplorerError> {
        let (explorer, _, _) = self.explorer_for_profile(&profile_id)?;
        self.runtime.block_on(async {
            explorer
                .describe_table(&database, &table)
                .await
                .map(|columns| columns.into_iter().map(column_record).collect())
                .map_err(|error| map_connector_error(&error))
        })
    }

    /// Fetches one bounded offset page with an optional validated sort and filter.
    pub fn browse_page(
        &self,
        profile_id: String,
        database: String,
        table: String,
        input: TableBrowseInput,
    ) -> Result<TablePageRecord, ExplorerError> {
        let started = Instant::now();
        tracing::info!(event = "table_page", phase = "start");
        let result = (|| {
            let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(&profile_id)?;
            let request = browse_request(input);
            self.runtime.block_on(async {
                explorer
                    .fetch_page(&database, &table, &request)
                    .await
                    .map(|page| table_page_record(page, pool_reused, connection_ms))
                    .map_err(|error| map_connector_error(&error))
            })
        })();
        log_table_page_result(&result, started);
        result
    }

    /// Compatibility convenience for the first unfiltered page.
    pub fn browse_first_page(
        &self,
        profile_id: String,
        database: String,
        table: String,
        row_limit: u32,
    ) -> Result<TablePageRecord, ExplorerError> {
        let (explorer, pool_reused, connection_ms) = self.explorer_for_profile(&profile_id)?;
        let request = TableBrowseRequest {
            offset: 0,
            page_size: row_limit,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        };
        self.runtime.block_on(async {
            explorer
                .fetch_page(&database, &table, &request)
                .await
                .map(|page| table_page_record(page, pool_reused, connection_ms))
                .map_err(|error| map_connector_error(&error))
        })
    }
}

impl ExplorerEngine {
    fn explorer_for_profile(
        &self,
        profile_id: &str,
    ) -> Result<(MySqlExplorer, bool, u64), ExplorerError> {
        validate_profile_id(profile_id)?;
        let started = Instant::now();
        if let Some(explorer) = self
            .explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .get(profile_id)
            .cloned()
        {
            tracing::debug!(
                event = "pool_acquire",
                phase = "end",
                outcome = "success",
                pool_reused = true,
                elapsed_ms = elapsed_ms(started)
            );
            return Ok((explorer, true, elapsed_ms(started)));
        }

        tracing::info!(event = "pool_acquire", phase = "start", pool_reused = false);
        let config = match self.connection_config(profile_id) {
            Ok(config) => config,
            Err(error) => {
                tracing::error!(
                    event = "pool_acquire",
                    phase = "end",
                    outcome = "failure",
                    pool_reused = false,
                    elapsed_ms = elapsed_ms(started),
                    error_kind = explorer_error_kind(&error)
                );
                return Err(error);
            }
        };
        let Ok(explorer) = self.runtime.block_on(MySqlExplorer::connect(&config)) else {
            tracing::error!(
                event = "pool_acquire",
                phase = "end",
                outcome = "failure",
                pool_reused = false,
                elapsed_ms = elapsed_ms(started),
                error_kind = "connection"
            );
            return Err(ExplorerError::Connection);
        };
        self.explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .insert(profile_id.to_owned(), explorer.clone());
        tracing::info!(
            event = "pool_acquire",
            phase = "end",
            outcome = "success",
            pool_reused = false,
            elapsed_ms = elapsed_ms(started)
        );
        Ok((explorer, false, elapsed_ms(started)))
    }

    fn invalidate_explorer(&self, profile_id: &str) -> Result<(), ExplorerError> {
        self.explorers
            .lock()
            .map_err(|_| ExplorerError::Initialization)?
            .remove(profile_id);
        Ok(())
    }

    fn connection_config(&self, profile_id: &str) -> Result<ConnectionConfig, ExplorerError> {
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
        Ok(ConnectionConfig {
            host: profile.host().to_owned(),
            port: profile.port(),
            username: profile.username().to_owned(),
            password: credential.credential().expose().to_owned(),
            access_mode: profile.access_mode(),
            tls_mode: profile.tls_mode(),
        })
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
}

fn profile_from_input(input: &ConnectionProfileInput) -> Result<ConnectionProfile, ExplorerError> {
    validate_profile_id(&input.id)?;
    if input.name.trim().is_empty()
        || input.host.trim().is_empty()
        || input.port == 0
        || input.name.len() > 256
        || input.host.len() > 255
        || input.username.len() > 256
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
    let access_mode = access_mode_from_ffi(input.access_mode);
    Ok(ConnectionProfile::new_with_folder(
        ConnectionProfileId::new(&input.id),
        input.name.trim(),
        input.host.trim(),
        input.port,
        input.username.trim(),
        access_mode,
        tls_mode_from_ffi(input.tls_mode),
        input
            .default_database
            .clone()
            .filter(|value| !value.is_empty()),
        input
            .folder
            .clone()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty()),
    ))
}

fn validate_profile_id(profile_id: &str) -> Result<(), ExplorerError> {
    if profile_id.is_empty() || profile_id.len() > 128 || profile_id.contains('\0') {
        Err(ExplorerError::InvalidProfile)
    } else {
        Ok(())
    }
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
    }
}

fn column_record(column: ColumnDescription) -> TableColumnRecord {
    TableColumnRecord {
        name: column.name,
        data_type: column.data_type,
        nullable: column.nullable,
        column_key: column.column_key,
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
        TableFilterOperator::Equal => FilterOperator::Equal,
        TableFilterOperator::NotEqual => FilterOperator::NotEqual,
        TableFilterOperator::GreaterThan => FilterOperator::GreaterThan,
        TableFilterOperator::GreaterOrEqual => FilterOperator::GreaterOrEqual,
        TableFilterOperator::LessThan => FilterOperator::LessThan,
        TableFilterOperator::LessOrEqual => FilterOperator::LessOrEqual,
        TableFilterOperator::IsNull => FilterOperator::IsNull,
        TableFilterOperator::IsNotNull => FilterOperator::IsNotNull,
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
            })
            .collect(),
        default_sort: input.default_sort.map(table_sort_from_input),
    }
}

fn table_page_record(page: TablePage, pool_reused: bool, connection_ms: u64) -> TablePageRecord {
    let row_count = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
    let column_count = u32::try_from(page.columns.len()).unwrap_or(u32::MAX);
    TablePageRecord {
        columns: page.columns.into_iter().map(column_record).collect(),
        rows: page.rows,
        offset: page.offset,
        page_size: page.page_size,
        has_more: page.has_more,
        connection_acquire_ms: connection_ms.saturating_add(page.metrics.connection_acquire_ms),
        metadata_ms: page.metrics.metadata_ms,
        query_decode_ms: page.metrics.query_decode_ms,
        pool_reused,
        row_count,
        column_count,
        effective_sort: page.effective_sort.map(table_sort_record),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn map_connector_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        _ => ExplorerError::Explorer,
    }
}

fn map_connection_error(error: &ConnectorError) -> ExplorerError {
    match error {
        ConnectorError::OperationTimedOut { .. } => ExplorerError::OperationTimedOut,
        _ => ExplorerError::Connection,
    }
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

const fn explorer_error_kind(error: &ExplorerError) -> &'static str {
    match error {
        ExplorerError::InvalidProfile => "invalid_profile",
        ExplorerError::ProfileNotFound => "profile_not_found",
        ExplorerError::Persistence => "persistence",
        ExplorerError::Connection => "connection",
        ExplorerError::Explorer => "explorer",
        ExplorerError::OperationTimedOut => "timeout",
        ExplorerError::Initialization => "initialization",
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
        browse_request, engine_health_for_version, explorer_error_kind, profile_from_input,
        test_draft_connection, BrowsePageSize, ConnectionProfileInput, EngineHealth,
        EngineHealthError, EngineStatus, ExplorerEngine, ExplorerError, ProfileAccessMode,
        ProfileTlsMode, TableBrowseInput, TableFilterInput, TableFilterOperator, TablePageRecord,
        TableSortDirection, TableSortInput,
    };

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

    fn assert_exported_browse_controls(
        engine: &ExplorerEngine,
        profile_id: &str,
        database: &str,
        table: &str,
        first_page: &TablePageRecord,
    ) {
        let first_column = first_page.columns.first().expect("columns").name.clone();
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
                    }],
                    default_sort: None,
                },
            )
            .expect("exported sort and filter should succeed");
        assert_eq!(filtered_sorted.offset, 0);
        assert!(filtered_sorted.rows.len() <= 25);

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
                )
                .expect("exported next page should succeed");
            assert_eq!(next_page.offset, 25);
            assert!(next_page.rows.len() <= 25);
        }
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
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
        profile.username.clear();
        profile.password.clear();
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
            .search_database_catalog(saved.id.clone(), Some(database.clone()))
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
            .table_catalog(saved.id.clone(), database.clone())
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
        assert!(first_page.rows.len() <= 25);
        assert_eq!(first_page.row_count as usize, first_page.rows.len());
        assert_eq!(first_page.column_count as usize, first_page.columns.len());
        assert_eq!(first_page.offset, 0);
        assert_eq!(first_page.page_size, 25);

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
}
