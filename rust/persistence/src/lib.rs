//! Reusable application-state persistence.

use std::{
    fmt::Write as _,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(unix)]
use std::{
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

use my_dbms_domain::{
    AccessMode, ConnectionEngine, FilterOperator, SortDirection, TableFilter, TableSort, TlsMode,
};
use rusqlite::{Connection, Transaction};
use thiserror::Error;

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "persistence";

/// Lower bound for the bundled `SQLite` version. Versions below this floor
/// predate the WAL-reset corruption fix (released in 3.51.3 and backported to
/// 3.50.7 / 3.44.6). That bug needs two connections writing the *same* database
/// file; this store keeps exactly one `rusqlite::Connection` per state file and
/// the Rune app's other state lives in a separate file, so the precondition is
/// not met. The floor is a downgrade guard, not a claim that the bundled
/// version itself contains the backport.
#[cfg(test)]
const MIN_SQLITE_VERSION: (u32, u32, u32) = (3, 44, 6);

/// Latest schema owned by this crate.
pub const CURRENT_SCHEMA_VERSION: u32 = 18;
pub const MAX_RECENT_DATABASES_PER_PROFILE: usize = 5;
const MAX_RECENT_DATABASES_PER_PROFILE_SQL: i64 = 5;
pub const MAX_RECENT_QUICK_CONNECTS: usize = 10;
const MAX_RECENT_QUICK_CONNECTS_SQL: i64 = 10;
/// Global cap for the durable visited-table LRU behind the palette's Recent
/// Tables route. One entry per profile/database/table triple.
pub const MAX_RECENT_VISITED_TABLES: usize = 50;
const MAX_RECENT_VISITED_TABLES_SQL: i64 = 50;

/// Cap on user-authored pinned tables per profile/database. Pins are durable
/// preferences, not a data cache; the cap only bounds accidental unbounded
/// growth and prunes the least-recently-added pin first.
pub const MAX_PINNED_TABLES_PER_SCOPE: usize = 200;
const MAX_PINNED_TABLES_PER_SCOPE_SQL: i64 = 200;
/// Cap on user-authored saved SQL snippets. Snippets are durable preferences;
/// the cap bounds the store and prunes the oldest first.
pub const MAX_SAVED_SNIPPETS: usize = 200;
const MAX_SAVED_SNIPPETS_SQL: i64 = 200;

/// Rune-only color tags for connection profiles. Stored in a dedicated table
/// keyed by profile ID; the shared `UniFFI` `ConnectionProfile` record is never
/// extended (the Swift app stays protected).
pub const COLOR_TAG_PALETTE: [&str; 8] = [
    "red", "orange", "yellow", "green", "blue", "purple", "pink", "gray",
];

/// Rune-only environment labels. Stored in a dedicated table keyed by profile
/// ID, like color tags. `unset` is represented by the absence of a row, so the
/// stored values are bounded to these three tokens only. Display-only: a label
/// never changes a profile's explicit access mode.
pub const ENVIRONMENT_LABELS: [&str; 3] = ["dev", "staging", "production"];

/// Page-size presets the table grid allows, mirrored from
/// `my_dbms_connectors::ALLOWED_PAGE_ROWS` since persistence must not depend
/// on the connectors crate.
pub const ALLOWED_DEFAULT_PAGE_SIZES: [u32; 4] = [25, 50, 100, 200];

/// Maximum age of a retained usage event. Older rows are pruned by the
/// idle-only cleanup task, never on the query path.
pub const MAX_USAGE_EVENT_AGE_DAYS: i64 = 90;
/// Upper bound for the durable usage-event store. The row cap below is sized
/// so the table stays under this budget even at maximum row width.
pub const MAX_USAGE_EVENTS_BYTES: i64 = 20 * 1024 * 1024;
/// Conservative row cap for the usage-event store: at the widest possible
/// row (~128 bytes including index entries) this stays under
/// [`MAX_USAGE_EVENTS_BYTES`]. Oldest rows are pruned first.
pub const MAX_USAGE_EVENT_ROWS: i64 = 131_072;
/// Estimated bytes per usage-event row, used only for the cleanup log line.
/// Rows hold one fixed enum string plus small integers, so this overstates
/// rather than understates reclaimed bytes.
pub const USAGE_EVENT_ESTIMATED_ROW_BYTES: i64 = 96;

/// Statements retained per connection by the prepared-statement cache.
/// Sized to cover the read repositories one navigation session touches
/// without evicting and re-preparing on every call.
const PREPARED_STATEMENT_CACHE_CAPACITY: usize = 32;

/// Rows pruned per byte-budget pass in
/// [`UsageEventRepository::enforce_retention`].
const USAGE_EVENT_PRUNE_BATCH_ROWS: i64 = 1000;

/// Upper bound on byte-budget passes so one cleanup run stays bounded even if
/// pruning cannot reach the budget.
const USAGE_EVENT_PRUNE_MAX_PASSES: usize = 64;

/// Text bytes one usage-event row contributes, shared by the whole-table
/// measurement and the per-row `RETURNING` payload of a prune pass so a
/// reclaimed-rows sum is exactly the amount a rescan would have reported.
const USAGE_EVENT_TEXT_BYTES_SQL: &str = "LENGTH(COALESCE(profile_name, '')) +
                         LENGTH(COALESCE(database_name, '')) +
                         LENGTH(COALESCE(table_name, '')) +
                         LENGTH(COALESCE(sort_column, '')) +
                         LENGTH(COALESCE(filter_summary, '')) +
                         LENGTH(COALESCE(sql_text, ''))";

/// Returns the component this adapter layer builds upon.
#[must_use]
pub const fn domain_component() -> &'static str {
    my_dbms_domain::COMPONENT_NAME
}

/// Stable, redacted persistence failures suitable for application boundaries.
#[derive(Debug, Error)]
pub enum PersistenceError {
    #[error("persistent state could not be opened")]
    OpenFailed(#[source] rusqlite::Error),
    #[error("persistent state operation failed")]
    OperationFailed(#[source] rusqlite::Error),
    #[error("persistent state file permissions could not be secured")]
    PermissionFailed,
    #[error("migration versions must be contiguous from version 1")]
    InvalidMigrationPlan,
    #[error("persistent state schema version {found} is newer than supported version {supported}")]
    UnsupportedSchema { found: u32, supported: u32 },
    #[error("recent database is invalid")]
    InvalidRecentDatabase,
    #[error("recent quick connect is invalid")]
    InvalidRecentQuickConnect,
    #[error("recent visited table is invalid")]
    InvalidRecentVisitedTable,
    #[error("default page size is invalid")]
    InvalidDefaultPageSize,
    #[error("default sort is invalid")]
    InvalidDefaultSort,
    #[error("connect timeout must be between {MIN_CONNECTION_TIMEOUT_SECS} and {MAX_CONNECTION_TIMEOUT_SECS} seconds")]
    InvalidConnectTimeout,
    #[error("query timeout must be between {MIN_CONNECTION_TIMEOUT_SECS} and {MAX_CONNECTION_TIMEOUT_SECS} seconds")]
    InvalidQueryTimeout,
    #[error("table browse preference is invalid")]
    InvalidTableBrowsePreference,
    #[error("table schema cache entry is invalid")]
    InvalidTableSchemaCache,
    #[error("database catalog cache entry is invalid")]
    InvalidDatabaseCatalogCache,
    #[error("table catalog cache entry is invalid")]
    InvalidTableCatalogCache,
    #[error("usage event is invalid")]
    InvalidUsageEvent,
    #[error("pinned table is invalid")]
    InvalidPinnedTable,
    #[error("saved snippet is invalid")]
    InvalidSavedSnippet,
    #[error("color tag is invalid")]
    InvalidColorTag,
    #[error("environment label is invalid")]
    InvalidEnvironmentLabel,
}

impl From<rusqlite::Error> for PersistenceError {
    fn from(error: rusqlite::Error) -> Self {
        Self::OperationFailed(error)
    }
}

/// One append-only schema migration.
#[derive(Clone, Copy, Debug)]
pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Application migrations. Feature-specific repositories append new entries.
pub const APP_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "create app settings",
        sql: "CREATE TABLE app_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);",
    },
    Migration {
        version: 2,
        name: "create prototype credentials",
        sql: "CREATE TABLE credentials (
                  credential_id TEXT PRIMARY KEY NOT NULL,
                  profile_id TEXT NOT NULL UNIQUE,
                  cleartext_password TEXT NOT NULL
              );",
    },
    Migration {
        version: 3,
        name: "create connection profiles",
        sql: "CREATE TABLE connection_profiles (
                  profile_id TEXT PRIMARY KEY NOT NULL,
                  name TEXT NOT NULL,
                  host TEXT NOT NULL,
                  port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
                  username TEXT NOT NULL,
                  environment TEXT NOT NULL,
                  access_mode TEXT NOT NULL,
                  tls_mode TEXT NOT NULL,
                  default_database TEXT
              );",
    },
    Migration {
        version: 4,
        name: "remove connection environment",
        sql: "CREATE TABLE connection_profiles_v4 (
                  profile_id TEXT PRIMARY KEY NOT NULL,
                  name TEXT NOT NULL,
                  host TEXT NOT NULL,
                  port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
                  username TEXT NOT NULL,
                  access_mode TEXT NOT NULL,
                  tls_mode TEXT NOT NULL,
                  default_database TEXT
              );
              INSERT INTO connection_profiles_v4(
                  profile_id, name, host, port, username, access_mode, tls_mode, default_database
              ) SELECT
                  profile_id, name, host, port, username, access_mode, tls_mode, default_database
                FROM connection_profiles;
              DROP TABLE connection_profiles;
              ALTER TABLE connection_profiles_v4 RENAME TO connection_profiles;",
    },
    Migration {
        version: 5,
        name: "create per-profile recent databases",
        sql: "CREATE TABLE recent_databases (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  recency INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name)
              );
              CREATE INDEX recent_databases_profile_recency
                  ON recent_databases(profile_id, recency DESC, database_name ASC);",
    },
    Migration {
        version: 6,
        name: "create per-table browse preferences",
        sql: "CREATE TABLE table_browse_preferences (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  table_name TEXT NOT NULL CHECK(length(table_name) BETWEEN 1 AND 64),
                  filters_json TEXT NOT NULL,
                  sort_column TEXT,
                  sort_direction TEXT,
                  PRIMARY KEY(profile_id, database_name, table_name),
                  CHECK((sort_column IS NULL) = (sort_direction IS NULL))
              );",
    },
    Migration {
        version: 7,
        name: "add connection profile folders",
        sql: "ALTER TABLE connection_profiles ADD COLUMN folder TEXT;",
    },
    Migration {
        version: 8,
        name: "create per-table schema cache",
        sql: "CREATE TABLE table_schema_cache (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  table_name TEXT NOT NULL CHECK(length(table_name) BETWEEN 1 AND 64),
                  columns_json TEXT NOT NULL,
                  cached_at INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name, table_name)
              );",
    },
    Migration {
        version: 9,
        name: "create database and table catalog cache",
        sql: "CREATE TABLE database_catalog_cache (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  databases_json TEXT NOT NULL,
                  has_more INTEGER NOT NULL,
                  cached_at INTEGER NOT NULL,
                  PRIMARY KEY(profile_id)
              );
              CREATE TABLE table_catalog_cache (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  tables_json TEXT NOT NULL,
                  has_more INTEGER NOT NULL,
                  cached_at INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name)
              );",
    },
    Migration {
        version: 10,
        name: "add overview stats and indexes to table schema cache",
        sql: "ALTER TABLE table_schema_cache ADD COLUMN stats_json TEXT;
              ALTER TABLE table_schema_cache ADD COLUMN indexes_json TEXT;",
    },
    Migration {
        version: 11,
        name: "create global recent quick connects",
        sql: "CREATE TABLE recent_quick_connects (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  table_name TEXT NOT NULL CHECK(length(table_name) BETWEEN 1 AND 64),
                  recency INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name)
              );
              CREATE INDEX recent_quick_connects_recency
                  ON recent_quick_connects(recency DESC, profile_id ASC, database_name ASC);",
    },
    Migration {
        version: 12,
        name: "create global recent visited tables",
        sql: "CREATE TABLE recent_visited_tables (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  table_name TEXT NOT NULL CHECK(length(table_name) BETWEEN 1 AND 64),
                  recency INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name, table_name)
              );
              CREATE INDEX recent_visited_tables_recency
                  ON recent_visited_tables(recency DESC, profile_id ASC, database_name ASC, table_name ASC);",
    },
    Migration {
        version: 13,
        name: "create privacy-safe usage events",
        sql: "CREATE TABLE usage_events (
                  id INTEGER PRIMARY KEY AUTOINCREMENT,
                  recorded_at INTEGER NOT NULL,
                  event_kind TEXT NOT NULL CHECK(event_kind IN (
                      'browse_page', 'table_open', 'filter_apply', 'filter_clear',
                      'sort_apply', 'session_probe', 'session_restore',
                      'inspector_open', 'query_run', 'session_summary'
                  )),
                  offset_bucket INTEGER CHECK(offset_bucket IS NULL OR offset_bucket BETWEEN 0 AND 2),
                  page_size INTEGER CHECK(page_size IS NULL OR page_size IN (25, 50, 100, 200)),
                  filter_count INTEGER CHECK(filter_count IS NULL OR (filter_count BETWEEN 0 AND 256)),
                  has_explicit_sort INTEGER CHECK(has_explicit_sort IS NULL OR has_explicit_sort IN (0, 1)),
                  refresh INTEGER CHECK(refresh IS NULL OR refresh IN (0, 1)),
                  cache_hit INTEGER CHECK(cache_hit IS NULL OR cache_hit IN (0, 1)),
                  tab_count INTEGER CHECK(tab_count IS NULL OR (tab_count BETWEEN 0 AND 64)),
                  duration_ms INTEGER CHECK(duration_ms IS NULL OR (duration_ms BETWEEN 0 AND 3600000)),
                  profile_name TEXT CHECK(profile_name IS NULL OR (length(profile_name) BETWEEN 1 AND 256)),
                  database_name TEXT CHECK(database_name IS NULL OR (length(database_name) BETWEEN 1 AND 64)),
                  table_name TEXT CHECK(table_name IS NULL OR (length(table_name) BETWEEN 1 AND 64)),
                  sort_column TEXT CHECK(sort_column IS NULL OR (length(sort_column) BETWEEN 1 AND 64)),
                  sort_indexed INTEGER CHECK(sort_indexed IS NULL OR sort_indexed IN (0, 1)),
                  limit_value INTEGER CHECK(limit_value IS NULL OR (limit_value BETWEEN 0 AND 100000)),
                  offset_value INTEGER CHECK(offset_value IS NULL OR offset_value >= 0),
                  filter_summary TEXT CHECK(filter_summary IS NULL OR length(filter_summary) <= 4096),
                  sql_text TEXT CHECK(sql_text IS NULL OR length(sql_text) <= 8192)
              );
              CREATE INDEX usage_events_recorded_at
                  ON usage_events(recorded_at);
              CREATE INDEX usage_events_kind_recorded_at
                  ON usage_events(event_kind, recorded_at);",
    },
    Migration {
        version: 14,
        name: "add engine and d1 account to connection profiles",
        sql: "ALTER TABLE connection_profiles ADD COLUMN engine TEXT NOT NULL DEFAULT 'mysql'
                  CHECK(engine IN ('mysql', 'd1'));
              ALTER TABLE connection_profiles ADD COLUMN d1_account_id TEXT;",
    },
    Migration {
        version: 15,
        name: "create per-profile pinned tables",
        sql: "CREATE TABLE pinned_tables (
                  profile_id TEXT NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  database_name TEXT NOT NULL CHECK(length(database_name) BETWEEN 1 AND 64),
                  table_name TEXT NOT NULL CHECK(length(table_name) BETWEEN 1 AND 64),
                  position INTEGER NOT NULL,
                  PRIMARY KEY(profile_id, database_name, table_name)
              );
              CREATE INDEX pinned_tables_order
                  ON pinned_tables(profile_id, database_name, position ASC, table_name ASC);",
    },
    Migration {
        version: 16,
        name: "create saved SQL snippets",
        sql: "CREATE TABLE saved_snippets (
                  snippet_id TEXT PRIMARY KEY NOT NULL,
                  name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 120),
                  sql TEXT NOT NULL CHECK(length(sql) BETWEEN 1 AND 1000000),
                  created_at INTEGER NOT NULL
              );
              CREATE INDEX saved_snippets_name ON saved_snippets(name ASC);",
    },
    Migration {
        version: 17,
        name: "create Rune-only connection color tags",
        sql: "CREATE TABLE connection_color_tags (
                  profile_id TEXT PRIMARY KEY NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  color TEXT NOT NULL CHECK(color IN (
                      'red', 'orange', 'yellow', 'green', 'blue', 'purple', 'pink', 'gray'
                  ))
              );",
    },
    Migration {
        version: 18,
        name: "create Rune-only connection environment labels",
        sql: "CREATE TABLE connection_environments (
                  profile_id TEXT PRIMARY KEY NOT NULL REFERENCES connection_profiles(profile_id) ON DELETE CASCADE,
                  environment TEXT NOT NULL CHECK(environment IN ('dev', 'staging', 'production'))
              );",
    },
];

/// A single `SQLite` connection and its transaction/migration boundary.
///
/// This type is intentionally used synchronously from a background engine
/// executor. It is not a global and must never be called on the UI actor.
pub struct PersistentStore {
    connection: Connection,
}

impl PersistentStore {
    /// Opens a disposable store and migrates it to the application schema.
    ///
    /// # Errors
    /// Returns a redacted error when the store cannot open, configure, or migrate.
    pub fn open_in_memory() -> Result<Self, PersistenceError> {
        let connection = Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        let mut store = Self { connection };
        store.configure()?;
        store.migrate(APP_MIGRATIONS)?;
        Ok(store)
    }

    /// Opens a private file-backed store and migrates it to the application schema.
    ///
    /// # Errors
    /// Returns a redacted error when the store cannot open, configure, or migrate.
    pub fn open_file(path: &Path) -> Result<Self, PersistenceError> {
        #[cfg(unix)]
        {
            // Create with the final mode before SQLite sees the path: opening
            // first and chmod-ing afterwards leaves a brief umask window where
            // the state file (and its WAL sidecars) can be group/world readable.
            let mut options = fs::OpenOptions::new();
            options.mode(0o600).create(true).write(true);
            options
                .open(path)
                .map_err(|_| PersistenceError::PermissionFailed)?;
        }
        let connection = Connection::open(path).map_err(PersistenceError::OpenFailed)?;
        // Pre-existing files may carry a looser mode; keep the repair step.
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|_| PersistenceError::PermissionFailed)?;
        let mut store = Self { connection };
        store.configure()?;
        store.migrate(APP_MIGRATIONS)?;
        Ok(store)
    }

    fn configure(&self) -> Result<(), PersistenceError> {
        // WAL with synchronous = NORMAL stays durable across app crashes;
        // only an OS or power loss may drop the latest transactions, an
        // accepted trade-off for local-only prototype state.
        self.connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -8192;
                 PRAGMA journal_size_limit = 4194304;",
            )
            .map_err(PersistenceError::OperationFailed)?;
        // Hot-path repositories reuse cached statements; the rusqlite default
        // of 16 slots is below the working set of one navigation session, so
        // a smaller cache would evict and re-prepare on every call.
        self.connection
            .set_prepared_statement_cache_capacity(PREPARED_STATEMENT_CACHE_CAPACITY);
        Ok(())
    }

    /// Returns the current `PRAGMA user_version` value.
    ///
    /// # Errors
    /// Returns a redacted operation error when the schema version cannot be read.
    pub fn schema_version(&self) -> Result<u32, PersistenceError> {
        self.connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(PersistenceError::OperationFailed)
    }

    /// Returns the current `PRAGMA data_version` value for this connection.
    ///
    /// The value differs between two reads on this connection when some other
    /// connection committed changes to the same database file, which lets
    /// in-process caches detect external writes cheaply.
    ///
    /// # Errors
    /// Returns a redacted operation error when the value cannot be read.
    pub fn data_version(&self) -> Result<i64, PersistenceError> {
        self.connection
            .pragma_query_value(None, "data_version", |row| row.get(0))
            .map_err(PersistenceError::OperationFailed)
    }

    /// Applies every pending migration atomically. Down migrations are unsupported.
    ///
    /// # Errors
    /// Returns an error for an invalid plan, future schema, or failed transaction.
    pub fn migrate(&mut self, migrations: &[Migration]) -> Result<(), PersistenceError> {
        validate_migrations(migrations)?;
        let supported = migrations.last().map_or(0, |migration| migration.version);
        let found = self.schema_version()?;
        if found > supported {
            return Err(PersistenceError::UnsupportedSchema { found, supported });
        }

        if found == supported {
            return Ok(());
        }

        let transaction = self
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        for migration in migrations
            .iter()
            .filter(|migration| migration.version > found)
        {
            transaction
                .execute_batch(migration.sql)
                .map_err(PersistenceError::OperationFailed)?;
            transaction
                .pragma_update(None, "user_version", migration.version)
                .map_err(PersistenceError::OperationFailed)?;
        }
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Runs one application operation atomically.
    ///
    /// # Errors
    /// Returns the operation error and rolls back the transaction on failure.
    pub fn with_transaction<T>(
        &mut self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T, PersistenceError>,
    ) -> Result<T, PersistenceError> {
        let transaction = self
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        let result = operation(&transaction)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(result)
    }

    /// Creates a typed settings repository over this store.
    #[must_use]
    pub const fn settings(&mut self) -> SettingsRepository<'_> {
        SettingsRepository { store: self }
    }

    /// Creates a typed credential repository over this store.
    ///
    /// Credentials are intentionally cleartext during the local prototype. This
    /// boundary makes replacement with an encrypted provider possible without
    /// exposing passwords through the rest of the persistence API.
    #[must_use]
    pub const fn credentials(&mut self) -> CredentialRepository<'_> {
        CredentialRepository { store: self }
    }

    /// Creates a typed repository for non-secret connection profile details.
    #[must_use]
    pub const fn connection_profiles(&mut self) -> ConnectionProfileRepository<'_> {
        ConnectionProfileRepository { store: self }
    }

    /// Creates a typed repository for the small, non-secret database MRU.
    #[must_use]
    pub const fn recent_databases(&mut self) -> RecentDatabaseRepository<'_> {
        RecentDatabaseRepository { store: self }
    }

    /// Creates a typed repository for the global quick-connect destination MRU.
    #[must_use]
    pub const fn recent_quick_connects(&mut self) -> RecentQuickConnectRepository<'_> {
        RecentQuickConnectRepository { store: self }
    }

    /// Creates a typed repository for the global visited-table LRU.
    #[must_use]
    pub const fn recent_visited_tables(&mut self) -> RecentVisitedTableRepository<'_> {
        RecentVisitedTableRepository { store: self }
    }

    /// Creates a typed repository for the per-table browse preference snapshot.
    #[must_use]
    pub const fn table_browse_preferences(&mut self) -> TableBrowsePreferenceRepository<'_> {
        TableBrowsePreferenceRepository { store: self }
    }

    /// Creates a typed repository for the durable per-table column-metadata cache.
    #[must_use]
    pub const fn table_schema_cache(&mut self) -> TableSchemaCacheRepository<'_> {
        TableSchemaCacheRepository { store: self }
    }

    /// Creates a typed repository for the durable per-profile database-name catalog cache.
    #[must_use]
    pub const fn database_catalog_cache(&mut self) -> DatabaseCatalogCacheRepository<'_> {
        DatabaseCatalogCacheRepository { store: self }
    }

    /// Creates a typed repository for the durable per-database table-name catalog cache.
    #[must_use]
    pub const fn table_catalog_cache(&mut self) -> TableCatalogCacheRepository<'_> {
        TableCatalogCacheRepository { store: self }
    }

    #[cfg(test)]
    fn connection(&self) -> &Connection {
        &self.connection
    }
}

fn validate_migrations(migrations: &[Migration]) -> Result<(), PersistenceError> {
    if migrations
        .iter()
        .enumerate()
        .any(|(index, migration)| migration.version != u32::try_from(index + 1).unwrap_or(u32::MAX))
    {
        return Err(PersistenceError::InvalidMigrationPlan);
    }
    Ok(())
}

fn validate_connection_timeout_secs(seconds: u32) -> Result<(), ()> {
    if (MIN_CONNECTION_TIMEOUT_SECS..=MAX_CONNECTION_TIMEOUT_SECS).contains(&seconds) {
        Ok(())
    } else {
        Err(())
    }
}

/// A non-secret settings key. Feature repositories should define their own types.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SettingKey(String);

impl SettingKey {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

/// A non-secret settings value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingValue(String);

impl SettingValue {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

const DEFAULT_PAGE_SIZE_SETTING_KEY: &str = "browse.default_page_size";
const DEFAULT_SORT_SETTING_KEY: &str = "browse.default_sort";
const CONNECT_TIMEOUT_SETTING_KEY: &str = "connection.connect_timeout_secs";
const QUERY_TIMEOUT_SETTING_KEY: &str = "connection.query_timeout_secs";

/// Inclusive lower bound accepted for the connect and query timeout settings.
pub const MIN_CONNECTION_TIMEOUT_SECS: u32 = 1;
/// Inclusive upper bound accepted for the connect and query timeout settings.
pub const MAX_CONNECTION_TIMEOUT_SECS: u32 = 600;
/// Default connect timeout applied when no override has been saved.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u32 = 10;
/// Default page/general query timeout applied when no override has been saved.
pub const DEFAULT_QUERY_TIMEOUT_SECS: u32 = 60;

/// Typed repository demonstrating reuse of the store without a generic ORM.
pub struct SettingsRepository<'a> {
    store: &'a mut PersistentStore,
}

impl SettingsRepository<'_> {
    /// Reads the durable default page size, if one has been set.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored value is
    /// not one of [`ALLOWED_DEFAULT_PAGE_SIZES`].
    pub fn read_default_page_size(&self) -> Result<Option<u32>, PersistenceError> {
        let Some(value) = self.read(&SettingKey::new(DEFAULT_PAGE_SIZE_SETTING_KEY))? else {
            return Ok(None);
        };
        let page_size: u32 = value
            .as_str()
            .parse()
            .map_err(|_| PersistenceError::InvalidDefaultPageSize)?;
        if ALLOWED_DEFAULT_PAGE_SIZES.contains(&page_size) {
            Ok(Some(page_size))
        } else {
            Err(PersistenceError::InvalidDefaultPageSize)
        }
    }

    /// Writes the durable default page size.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidDefaultPageSize`] when `page_size`
    /// is not one of [`ALLOWED_DEFAULT_PAGE_SIZES`], or a redacted error when
    /// the write fails.
    pub fn write_default_page_size(&mut self, page_size: u32) -> Result<(), PersistenceError> {
        if !ALLOWED_DEFAULT_PAGE_SIZES.contains(&page_size) {
            return Err(PersistenceError::InvalidDefaultPageSize);
        }
        self.write(
            &SettingKey::new(DEFAULT_PAGE_SIZE_SETTING_KEY),
            &SettingValue::new(page_size.to_string()),
        )
    }

    /// Reads the durable default sort rule, if one has been set.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored value is corrupt.
    pub fn read_default_sort(&self) -> Result<Option<TableSort>, PersistenceError> {
        let Some(value) = self.read(&SettingKey::new(DEFAULT_SORT_SETTING_KEY))? else {
            return Ok(None);
        };
        decode_default_sort(value.as_str()).map(Some)
    }

    /// Writes the durable default sort rule.
    ///
    /// # Errors
    /// Returns a redacted error when the write cannot be completed.
    pub fn write_default_sort(&mut self, sort: &TableSort) -> Result<(), PersistenceError> {
        self.write(
            &SettingKey::new(DEFAULT_SORT_SETTING_KEY),
            &SettingValue::new(encode_default_sort(sort)),
        )
    }

    /// Reads the durable connect timeout override, if one has been set.
    /// Returns [`None`] when unset, meaning the caller should apply its own
    /// default (currently [`DEFAULT_CONNECT_TIMEOUT_SECS`]).
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidConnectTimeout`] when the stored
    /// value is out of range or unparseable, or a redacted error when the
    /// query fails.
    pub fn read_connect_timeout_secs(&self) -> Result<Option<u32>, PersistenceError> {
        let Some(value) = self.read(&SettingKey::new(CONNECT_TIMEOUT_SETTING_KEY))? else {
            return Ok(None);
        };
        let seconds: u32 = value
            .as_str()
            .parse()
            .map_err(|_| PersistenceError::InvalidConnectTimeout)?;
        validate_connection_timeout_secs(seconds)
            .map_err(|()| PersistenceError::InvalidConnectTimeout)?;
        Ok(Some(seconds))
    }

    /// Writes the durable connect timeout override.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidConnectTimeout`] when `seconds` is
    /// outside `[MIN_CONNECTION_TIMEOUT_SECS, MAX_CONNECTION_TIMEOUT_SECS]`,
    /// or a redacted error when the write fails.
    pub fn write_connect_timeout_secs(&mut self, seconds: u32) -> Result<(), PersistenceError> {
        validate_connection_timeout_secs(seconds)
            .map_err(|()| PersistenceError::InvalidConnectTimeout)?;
        self.write(
            &SettingKey::new(CONNECT_TIMEOUT_SETTING_KEY),
            &SettingValue::new(seconds.to_string()),
        )
    }

    /// Reads the durable page/general query timeout override, if one has
    /// been set. Returns [`None`] when unset, meaning the caller should
    /// apply its own default (currently [`DEFAULT_QUERY_TIMEOUT_SECS`]).
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidQueryTimeout`] when the stored
    /// value is out of range or unparseable, or a redacted error when the
    /// query fails.
    pub fn read_query_timeout_secs(&self) -> Result<Option<u32>, PersistenceError> {
        let Some(value) = self.read(&SettingKey::new(QUERY_TIMEOUT_SETTING_KEY))? else {
            return Ok(None);
        };
        let seconds: u32 = value
            .as_str()
            .parse()
            .map_err(|_| PersistenceError::InvalidQueryTimeout)?;
        validate_connection_timeout_secs(seconds)
            .map_err(|()| PersistenceError::InvalidQueryTimeout)?;
        Ok(Some(seconds))
    }

    /// Writes the durable page/general query timeout override.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidQueryTimeout`] when `seconds` is
    /// outside `[MIN_CONNECTION_TIMEOUT_SECS, MAX_CONNECTION_TIMEOUT_SECS]`,
    /// or a redacted error when the write fails.
    pub fn write_query_timeout_secs(&mut self, seconds: u32) -> Result<(), PersistenceError> {
        validate_connection_timeout_secs(seconds)
            .map_err(|()| PersistenceError::InvalidQueryTimeout)?;
        self.write(
            &SettingKey::new(QUERY_TIMEOUT_SETTING_KEY),
            &SettingValue::new(seconds.to_string()),
        )
    }

    /// Reads a setting through a prepared statement.
    ///
    /// # Errors
    /// Returns a redacted operation error when the query fails.
    pub fn read(&self, key: &SettingKey) -> Result<Option<SettingValue>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached("SELECT value FROM app_settings WHERE key = ?1")
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([&key.0])
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(|row| {
                row.get(0)
                    .map(SettingValue)
                    .map_err(PersistenceError::OperationFailed)
            })
            .transpose()
    }

    /// Inserts or replaces a setting through a prepared statement.
    ///
    /// # Errors
    /// Returns a redacted operation error when the write fails.
    pub fn write(
        &mut self,
        key: &SettingKey,
        value: &SettingValue,
    ) -> Result<(), PersistenceError> {
        self.store
            .connection
            .execute(
                "INSERT INTO app_settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                (&key.0, &value.0),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Removes a setting and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted operation error when the deletion fails.
    pub fn remove(&mut self, key: &SettingKey) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute("DELETE FROM app_settings WHERE key = ?1", [&key.0])
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }
}

/// Stable identifier for a saved database connection profile.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ConnectionProfileId(String);

impl ConnectionProfileId {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Non-secret, persisted connection profile details.
///
/// The associated password is deliberately stored and retrieved through the
/// credential repository, never represented by this type.
#[derive(Clone, Eq, PartialEq)]
pub struct ConnectionProfile {
    id: ConnectionProfileId,
    name: String,
    engine: ConnectionEngine,
    host: String,
    port: u16,
    username: String,
    access_mode: AccessMode,
    tls_mode: TlsMode,
    default_database: Option<String>,
    folder: Option<String>,
    d1_account_id: Option<String>,
}

/// Host and port recorded for D1 profiles. D1 is reached through the Cloudflare
/// API over HTTPS, so these describe the real transport. The columns are NOT NULL
/// and the port has a CHECK constraint, so a placeholder would be rejected.
const D1_TRANSPORT_HOST: &str = "api.cloudflare.com";
const D1_TRANSPORT_PORT: u16 = 443;

impl ConnectionProfile {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: ConnectionProfileId,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        access_mode: AccessMode,
        tls_mode: TlsMode,
        default_database: Option<String>,
    ) -> Self {
        Self::new_with_folder(
            id,
            name,
            host,
            port,
            username,
            access_mode,
            tls_mode,
            default_database,
            None,
        )
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_folder(
        id: ConnectionProfileId,
        name: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        access_mode: AccessMode,
        tls_mode: TlsMode,
        default_database: Option<String>,
        folder: Option<String>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            engine: ConnectionEngine::MySql,
            host: host.into(),
            port,
            username: username.into(),
            access_mode,
            tls_mode,
            default_database,
            folder,
            d1_account_id: None,
        }
    }

    /// A D1 profile. D1 has no username or password, and its database
    /// is stored as the default database so the browse flow stays shared. D1
    /// writes run through the same wrangler CLI as its reads, so the access
    /// mode is the user's explicit choice, honored like any profile.
    #[must_use]
    pub fn new_d1(
        id: ConnectionProfileId,
        name: impl Into<String>,
        database: impl Into<String>,
        account_id: Option<String>,
        access_mode: AccessMode,
        folder: Option<String>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            engine: ConnectionEngine::D1,
            host: D1_TRANSPORT_HOST.to_owned(),
            port: D1_TRANSPORT_PORT,
            username: String::new(),
            access_mode,
            tls_mode: TlsMode::Required,
            default_database: Some(database.into()),
            folder,
            d1_account_id: account_id,
        }
    }

    #[must_use]
    pub fn id(&self) -> &ConnectionProfileId {
        &self.id
    }
    #[must_use]
    pub const fn engine(&self) -> ConnectionEngine {
        self.engine
    }
    #[must_use]
    pub fn d1_account_id(&self) -> Option<&str> {
        self.d1_account_id.as_deref()
    }
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }
    #[must_use]
    pub fn username(&self) -> &str {
        &self.username
    }
    #[must_use]
    pub const fn access_mode(&self) -> AccessMode {
        self.access_mode
    }
    #[must_use]
    pub const fn tls_mode(&self) -> TlsMode {
        self.tls_mode
    }
    #[must_use]
    pub fn default_database(&self) -> Option<&str> {
        self.default_database.as_deref()
    }

    #[must_use]
    pub fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }
}

impl std::fmt::Debug for ConnectionProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("engine", &self.engine)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .field("default_database", &self.default_database)
            .field("folder", &self.folder)
            .field("d1_account_id", &self.d1_account_id)
            .finish()
    }
}

/// Typed repository for the durable, non-secret portion of connection profiles.
pub struct ConnectionProfileRepository<'a> {
    store: &'a mut PersistentStore,
}

impl ConnectionProfileRepository<'_> {
    /// Lists profiles in stable display order without loading credentials.
    ///
    /// # Errors
    /// Returns a redacted operation error when the query cannot be completed.
    pub fn list(&self) -> Result<Vec<ConnectionProfile>, PersistenceError> {
        let mut statement = self.store.connection.prepare_cached(
            "SELECT profile_id, name, host, port, username, access_mode, tls_mode, default_database, folder, engine, d1_account_id
             FROM connection_profiles ORDER BY name COLLATE NOCASE, profile_id",
        ).map_err(PersistenceError::OperationFailed)?;
        let profiles = statement
            .query_map([], connection_profile_from_row)
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(profiles)
    }

    /// Reads a profile without loading its credential.
    ///
    /// # Errors
    /// Returns a redacted operation error when the query cannot be completed.
    pub fn read(
        &self,
        id: &ConnectionProfileId,
    ) -> Result<Option<ConnectionProfile>, PersistenceError> {
        let mut statement = self.store.connection.prepare_cached(
            "SELECT profile_id, name, host, port, username, access_mode, tls_mode, default_database, folder, engine, d1_account_id
             FROM connection_profiles WHERE profile_id = ?1",
        ).map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([id.as_str()])
            .map_err(PersistenceError::OperationFailed)?;
        let profile = rows
            .next()
            .map_err(PersistenceError::OperationFailed)?
            .map(connection_profile_from_row)
            .transpose()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(profile)
    }

    /// Atomically saves the profile and its local-prototype credential.
    ///
    /// The credential is never returned from this API.
    ///
    /// # Errors
    /// Returns a redacted operation error and rolls back both writes on failure.
    pub fn save(
        &mut self,
        profile: &ConnectionProfile,
        password: &CleartextCredential,
    ) -> Result<(), PersistenceError> {
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO connection_profiles(
                profile_id, name, host, port, username, access_mode, tls_mode, default_database, folder,
                engine, d1_account_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(profile_id) DO UPDATE SET
                name = excluded.name, host = excluded.host, port = excluded.port,
                username = excluded.username, access_mode = excluded.access_mode,
                tls_mode = excluded.tls_mode,
                default_database = excluded.default_database,
                folder = excluded.folder,
                engine = excluded.engine, d1_account_id = excluded.d1_account_id",
                (
                    profile.id.as_str(),
                    profile.name(),
                    profile.host(),
                    i64::from(profile.port()),
                    profile.username(),
                    access_mode_to_storage(profile.access_mode()),
                    tls_mode_to_storage(profile.tls_mode()),
                    profile.default_database(),
                    profile.folder(),
                    engine_to_storage(profile.engine()),
                    profile.d1_account_id(),
                ),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction.execute(
            "INSERT INTO credentials(credential_id, profile_id, cleartext_password)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(profile_id) DO UPDATE SET cleartext_password = excluded.cleartext_password",
            (
                format!("credential:{}", profile.id.as_str()),
                profile.id.as_str(),
                password.expose(),
            ),
        ).map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Moves one profile between folders without touching its credential,
    /// connection settings or any cached explorer state.
    ///
    /// # Errors
    /// Returns a redacted operation error when the update cannot be completed.
    pub fn set_folder(
        &mut self,
        id: &ConnectionProfileId,
        folder: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        let changed = self
            .store
            .connection
            .execute(
                "UPDATE connection_profiles SET folder = ?2 WHERE profile_id = ?1",
                (id.as_str(), folder),
            )
            .map_err(PersistenceError::OperationFailed)?;
        Ok(changed != 0)
    }

    /// Atomically deletes a profile and its associated credential.
    ///
    /// # Errors
    /// Returns a redacted operation error and rolls back both deletes on failure.
    pub fn delete(&mut self, id: &ConnectionProfileId) -> Result<bool, PersistenceError> {
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM credentials WHERE profile_id = ?1",
                [id.as_str()],
            )
            .map_err(PersistenceError::OperationFailed)?;
        let changed = transaction
            .execute(
                "DELETE FROM connection_profiles WHERE profile_id = ?1",
                [id.as_str()],
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(changed != 0)
    }
}

/// Typed repository for the small, durable per-profile database MRU.
///
/// This holds only user-selected database names. It never stores catalog
/// metadata, table definitions, result pages, or workspace state.
pub struct RecentDatabaseRepository<'a> {
    store: &'a mut PersistentStore,
}

impl RecentDatabaseRepository<'_> {
    /// Records a selected database, promotes it to the front, and retains at
    /// most [`MAX_RECENT_DATABASES_PER_PROFILE`] entries for that profile.
    ///
    /// # Errors
    /// Returns a redacted error when the name is invalid or the atomic update
    /// cannot be completed.
    pub fn record(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
    ) -> Result<(), PersistenceError> {
        validate_recent_database_name(database_name)?;
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO recent_databases(profile_id, database_name, recency)
                 VALUES (?1, ?2, COALESCE((
                     SELECT MAX(recency) + 1 FROM recent_databases WHERE profile_id = ?1
                 ), 1))
                 ON CONFLICT(profile_id, database_name) DO UPDATE SET recency = excluded.recency",
                (profile_id.as_str(), database_name),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM recent_databases
                 WHERE profile_id = ?1
                   AND database_name NOT IN (
                       SELECT database_name FROM recent_databases
                       WHERE profile_id = ?1
                       ORDER BY recency DESC, database_name ASC
                       LIMIT ?2
                   )",
                (profile_id.as_str(), MAX_RECENT_DATABASES_PER_PROFILE_SQL),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists selected database names in most-recent-first order.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list(&self, profile_id: &ConnectionProfileId) -> Result<Vec<String>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT database_name FROM recent_databases
                 WHERE profile_id = ?1
                 ORDER BY recency DESC, database_name ASC
                 LIMIT ?2",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let databases = statement
            .query_map(
                (profile_id.as_str(), MAX_RECENT_DATABASES_PER_PROFILE_SQL),
                |row| row.get(0),
            )
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(databases)
    }
}

fn validate_recent_database_name(database_name: &str) -> Result<(), PersistenceError> {
    if database_name.is_empty()
        || database_name.len() > 64
        || database_name.contains('\0')
        || database_name.trim() != database_name
    {
        Err(PersistenceError::InvalidRecentDatabase)
    } else {
        Ok(())
    }
}

/// One durable quick-connect destination. The profile/database pair is the
/// MRU identity; recording another table for that pair replaces `table_name`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecentQuickConnect {
    pub profile_id: ConnectionProfileId,
    pub database_name: String,
    pub table_name: String,
}

/// Typed repository for the bounded, global quick-connect destination MRU.
pub struct RecentQuickConnectRepository<'a> {
    store: &'a mut PersistentStore,
}

impl RecentQuickConnectRepository<'_> {
    /// Records a destination, promotes its profile/database pair, replaces
    /// the pair's last table, and keeps only the ten newest distinct pairs.
    ///
    /// # Errors
    /// Returns a redacted error when an input name is invalid or the atomic
    /// update cannot be completed.
    pub fn record(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<(), PersistenceError> {
        validate_recent_quick_connect(profile_id, database_name, table_name)?;
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO recent_quick_connects(profile_id, database_name, table_name, recency)
                 VALUES (?1, ?2, ?3, COALESCE((
                     SELECT MAX(recency) + 1 FROM recent_quick_connects
                 ), 1))
                 ON CONFLICT(profile_id, database_name) DO UPDATE SET
                     table_name = excluded.table_name,
                     recency = excluded.recency",
                (profile_id.as_str(), database_name, table_name),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM recent_quick_connects
                 WHERE (profile_id, database_name) NOT IN (
                     SELECT profile_id, database_name FROM recent_quick_connects
                     ORDER BY recency DESC, profile_id ASC, database_name ASC
                     LIMIT ?1
                 )",
                [MAX_RECENT_QUICK_CONNECTS_SQL],
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists all global destinations in most-recent-first order.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list(&self) -> Result<Vec<RecentQuickConnect>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT profile_id, database_name, table_name FROM recent_quick_connects
                 ORDER BY recency DESC, profile_id ASC, database_name ASC
                 LIMIT ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let destinations = statement
            .query_map([MAX_RECENT_QUICK_CONNECTS_SQL], |row| {
                Ok(RecentQuickConnect {
                    profile_id: ConnectionProfileId::new(row.get::<_, String>(0)?),
                    database_name: row.get(1)?,
                    table_name: row.get(2)?,
                })
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(destinations)
    }
}

fn validate_recent_quick_connect(
    profile_id: &ConnectionProfileId,
    database_name: &str,
    table_name: &str,
) -> Result<(), PersistenceError> {
    let valid_profile = !profile_id.as_str().is_empty()
        && profile_id.as_str().len() <= 128
        && !profile_id.as_str().contains('\0');
    let valid_database = !database_name.is_empty()
        && database_name.len() <= 64
        && !database_name.contains('\0')
        && database_name.trim() == database_name;
    let valid_table = !table_name.is_empty()
        && table_name.len() <= 64
        && !table_name.contains('\0')
        && table_name.trim() == table_name;
    if valid_profile && valid_database && valid_table {
        Ok(())
    } else {
        Err(PersistenceError::InvalidRecentQuickConnect)
    }
}

/// One durable visited-table destination. The full profile/database/table
/// triple is the LRU identity: revisiting the same triple promotes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecentVisitedTable {
    pub profile_id: ConnectionProfileId,
    pub database_name: String,
    pub table_name: String,
}

/// Typed repository for the bounded, global visited-table LRU behind the
/// palette's Recent Tables route.
pub struct RecentVisitedTableRepository<'a> {
    store: &'a mut PersistentStore,
}

impl RecentVisitedTableRepository<'_> {
    /// Records a visited table, promotes the triple to the front, and keeps
    /// only the [`MAX_RECENT_VISITED_TABLES`] newest distinct triples.
    ///
    /// # Errors
    /// Returns a redacted error when an input name is invalid or the atomic
    /// update cannot be completed.
    pub fn record(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<(), PersistenceError> {
        validate_recent_visited_table(profile_id, database_name, table_name)?;
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO recent_visited_tables(profile_id, database_name, table_name, recency)
                 VALUES (?1, ?2, ?3, COALESCE((
                     SELECT MAX(recency) + 1 FROM recent_visited_tables
                 ), 1))
                 ON CONFLICT(profile_id, database_name, table_name) DO UPDATE SET
                     recency = excluded.recency",
                (profile_id.as_str(), database_name, table_name),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM recent_visited_tables
                 WHERE (profile_id, database_name, table_name) NOT IN (
                     SELECT profile_id, database_name, table_name FROM recent_visited_tables
                     ORDER BY recency DESC, profile_id ASC, database_name ASC, table_name ASC
                     LIMIT ?1
                 )",
                [MAX_RECENT_VISITED_TABLES_SQL],
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists all global destinations in most-recent-first order.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list(&self) -> Result<Vec<RecentVisitedTable>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT profile_id, database_name, table_name FROM recent_visited_tables
                 ORDER BY recency DESC, profile_id ASC, database_name ASC, table_name ASC
                 LIMIT ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let destinations = statement
            .query_map([MAX_RECENT_VISITED_TABLES_SQL], |row| {
                Ok(RecentVisitedTable {
                    profile_id: ConnectionProfileId::new(row.get::<_, String>(0)?),
                    database_name: row.get(1)?,
                    table_name: row.get(2)?,
                })
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(destinations)
    }
}

fn validate_recent_visited_table(
    profile_id: &ConnectionProfileId,
    database_name: &str,
    table_name: &str,
) -> Result<(), PersistenceError> {
    let valid_profile = !profile_id.as_str().is_empty()
        && profile_id.as_str().len() <= 128
        && !profile_id.as_str().contains('\0');
    let valid_database = !database_name.is_empty()
        && database_name.len() <= 64
        && !database_name.contains('\0')
        && database_name.trim() == database_name;
    let valid_table = !table_name.is_empty()
        && table_name.len() <= 64
        && !table_name.contains('\0')
        && table_name.trim() == table_name;
    if valid_profile && valid_database && valid_table {
        Ok(())
    } else {
        Err(PersistenceError::InvalidRecentVisitedTable)
    }
}

fn connection_profile_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<ConnectionProfile, rusqlite::Error> {
    let port: u16 = row.get(3)?;
    let access_mode: String = row.get(5)?;
    let tls_mode: String = row.get(6)?;
    let engine: String = row.get(9)?;
    let id = ConnectionProfileId::new(row.get::<_, String>(0)?);
    let name = row.get::<_, String>(1)?;
    let folder: Option<String> = row.get(8)?;
    match engine_from_storage(&engine)? {
        ConnectionEngine::MySql => Ok(ConnectionProfile::new_with_folder(
            id,
            name,
            row.get::<_, String>(2)?,
            port,
            row.get::<_, String>(4)?,
            access_mode_from_storage(&access_mode)?,
            tls_mode_from_storage(&tls_mode)?,
            row.get(7)?,
            folder,
        )),
        ConnectionEngine::D1 => {
            let database: Option<String> = row.get(7)?;
            Ok(ConnectionProfile::new_d1(
                id,
                name,
                database.unwrap_or_default(),
                row.get(10)?,
                access_mode_from_storage(&access_mode)?,
                folder,
            ))
        }
    }
}

fn engine_to_storage(value: ConnectionEngine) -> &'static str {
    match value {
        ConnectionEngine::MySql => "mysql",
        ConnectionEngine::D1 => "d1",
    }
}

fn engine_from_storage(value: &str) -> Result<ConnectionEngine, rusqlite::Error> {
    match value {
        "mysql" => Ok(ConnectionEngine::MySql),
        "d1" => Ok(ConnectionEngine::D1),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn access_mode_to_storage(value: AccessMode) -> &'static str {
    match value {
        AccessMode::ReadOnly => "read_only",
        AccessMode::ReadWrite => "read_write",
    }
}

fn access_mode_from_storage(value: &str) -> Result<AccessMode, rusqlite::Error> {
    match value {
        "read_only" => Ok(AccessMode::ReadOnly),
        "read_write" => Ok(AccessMode::ReadWrite),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn tls_mode_to_storage(value: TlsMode) -> &'static str {
    match value {
        TlsMode::Disabled => "disabled",
        TlsMode::Preferred => "preferred",
        TlsMode::Required => "required",
    }
}

fn tls_mode_from_storage(value: &str) -> Result<TlsMode, rusqlite::Error> {
    match value {
        "disabled" => Ok(TlsMode::Disabled),
        "preferred" => Ok(TlsMode::Preferred),
        "required" => Ok(TlsMode::Required),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

/// Stable identifier of the connection profile that owns a credential.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct CredentialProfileId(String);

impl CredentialProfileId {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Stable identifier of one stored credential.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct CredentialId(String);

impl CredentialId {
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A local-prototype password.
///
/// `Debug` is deliberately redacted so diagnostics never expose its value.
#[derive(Clone, Eq, PartialEq)]
pub struct CleartextCredential(String);

impl CleartextCredential {
    #[must_use]
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    /// Returns the password only to the connector boundary that must use it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for CleartextCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CleartextCredential(REDACTED)")
    }
}

/// Credential state stored for a single connection profile.
#[derive(Clone, Eq, PartialEq)]
pub struct StoredCredential {
    id: CredentialId,
    profile_id: CredentialProfileId,
    credential: CleartextCredential,
}

impl StoredCredential {
    #[must_use]
    pub fn new(
        id: CredentialId,
        profile_id: CredentialProfileId,
        credential: CleartextCredential,
    ) -> Self {
        Self {
            id,
            profile_id,
            credential,
        }
    }

    #[must_use]
    pub fn id(&self) -> &CredentialId {
        &self.id
    }

    #[must_use]
    pub fn profile_id(&self) -> &CredentialProfileId {
        &self.profile_id
    }

    #[must_use]
    pub fn credential(&self) -> &CleartextCredential {
        &self.credential
    }
}

impl std::fmt::Debug for StoredCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StoredCredential")
            .field("id", &self.id)
            .field("profile_id", &self.profile_id)
            .field("credential", &self.credential)
            .finish()
    }
}

/// Typed repository for the prototype's cleartext connection credentials.
pub struct CredentialRepository<'a> {
    store: &'a mut PersistentStore,
}

impl CredentialRepository<'_> {
    /// Inserts a credential, or replaces the credential for the same profile.
    ///
    /// Replacing a profile's credential retains its existing credential identity.
    ///
    /// # Errors
    /// Returns a redacted operation error when the write cannot be completed.
    pub fn create_or_replace(
        &mut self,
        credential: &StoredCredential,
    ) -> Result<StoredCredential, PersistenceError> {
        let (id, profile_id, password): (String, String, String) = self
            .store
            .connection
            .query_row(
                "INSERT INTO credentials(credential_id, profile_id, cleartext_password)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(profile_id) DO UPDATE SET
                   cleartext_password = excluded.cleartext_password
                 RETURNING credential_id, profile_id, cleartext_password",
                (
                    credential.id.as_str(),
                    credential.profile_id.as_str(),
                    credential.credential.expose(),
                ),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(PersistenceError::OperationFailed)?;
        Ok(StoredCredential::new(
            CredentialId::new(id),
            CredentialProfileId::new(profile_id),
            CleartextCredential::new(password),
        ))
    }

    /// Reads the credential associated with a profile.
    ///
    /// # Errors
    /// Returns a redacted operation error when the query cannot be completed.
    pub fn read(
        &self,
        profile_id: &CredentialProfileId,
    ) -> Result<Option<StoredCredential>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT credential_id, profile_id, cleartext_password
                 FROM credentials WHERE profile_id = ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([profile_id.as_str()])
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(stored_credential_from_row)
            .transpose()
    }

    /// Updates an existing credential by its stable identity.
    ///
    /// # Errors
    /// Returns a redacted operation error when the update cannot be completed.
    pub fn update(&mut self, credential: &StoredCredential) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute(
                "UPDATE credentials
                 SET profile_id = ?1, cleartext_password = ?2
                 WHERE credential_id = ?3",
                (
                    credential.profile_id.as_str(),
                    credential.credential.expose(),
                    credential.id.as_str(),
                ),
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes the credential associated with a profile and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted operation error when the deletion cannot be completed.
    pub fn delete(&mut self, profile_id: &CredentialProfileId) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM credentials WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }
}

fn stored_credential_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<StoredCredential, PersistenceError> {
    Ok(StoredCredential::new(
        CredentialId::new(
            row.get::<_, String>(0)
                .map_err(PersistenceError::OperationFailed)?,
        ),
        CredentialProfileId::new(
            row.get::<_, String>(1)
                .map_err(PersistenceError::OperationFailed)?,
        ),
        CleartextCredential::new(
            row.get::<_, String>(2)
                .map_err(PersistenceError::OperationFailed)?,
        ),
    ))
}

/// A table's last-used filters and sort, saved as a single replaced snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableBrowsePreference {
    filters: Vec<TableFilter>,
    sort: Option<TableSort>,
}

impl TableBrowsePreference {
    #[must_use]
    pub fn new(filters: Vec<TableFilter>, sort: Option<TableSort>) -> Self {
        Self { filters, sort }
    }

    #[must_use]
    pub fn filters(&self) -> &[TableFilter] {
        &self.filters
    }

    #[must_use]
    pub fn sort(&self) -> Option<&TableSort> {
        self.sort.as_ref()
    }
}

/// Typed repository for the single last-used filter/sort snapshot per table.
///
/// Every save replaces the whole row atomically; this is not an MRU list.
pub struct TableBrowsePreferenceRepository<'a> {
    store: &'a mut PersistentStore,
}

impl TableBrowsePreferenceRepository<'_> {
    /// Replaces the saved filters and sort for one table.
    ///
    /// # Errors
    /// Returns a redacted error when `database_name` or `table_name` is
    /// invalid, or when the write cannot be completed.
    pub fn save(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
        filters: &[TableFilter],
        sort: Option<&TableSort>,
    ) -> Result<(), PersistenceError> {
        validate_recent_database_name(database_name)
            .map_err(|_| PersistenceError::InvalidTableBrowsePreference)?;
        validate_table_browse_table_name(table_name)?;
        let filters_json = encode_table_filters(filters);
        let sort_column = sort.map(|sort| sort.column.as_str());
        let sort_direction = sort.map(|sort| sort_direction_to_storage(sort.direction));
        self.store
            .connection
            .execute(
                "INSERT INTO table_browse_preferences(
                    profile_id, database_name, table_name, filters_json, sort_column, sort_direction
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(profile_id, database_name, table_name) DO UPDATE SET
                    filters_json = excluded.filters_json,
                    sort_column = excluded.sort_column,
                    sort_direction = excluded.sort_direction",
                (
                    profile_id.as_str(),
                    database_name,
                    table_name,
                    filters_json,
                    sort_column,
                    sort_direction,
                ),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Loads the saved filters and sort for one table.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored row is corrupt.
    pub fn load(
        &self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<Option<TableBrowsePreference>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT filters_json, sort_column, sort_direction
                 FROM table_browse_preferences
                 WHERE profile_id = ?1 AND database_name = ?2 AND table_name = ?3",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query((profile_id.as_str(), database_name, table_name))
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(table_browse_preference_from_row)
            .transpose()
    }
}

/// One cached column's descriptive fields, mirroring
/// `my_dbms_connectors::ColumnDescription` without persistence depending on
/// the connectors crate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub column_key: String,
    pub is_auto_increment: bool,
}

/// One cached index definition, mirroring
/// `my_dbms_connectors::TableIndexDescription`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedTableIndex {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub index_type: String,
    pub cardinality: Option<u64>,
}

/// Cached table-level statistics, mirroring `my_dbms_connectors::TableStats`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedTableStats {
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

/// One durable per-table schema-cache entry. Statistics and indexes ride the
/// same row as the columns; both stay absent when only columns were written.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CachedTableSchema {
    pub columns: Vec<CachedColumn>,
    pub stats: Option<CachedTableStats>,
    pub indexes: Vec<CachedTableIndex>,
}

/// Typed repository for the durable per-table column-metadata cache.
///
/// Table schemas change rarely for this product's tenant databases, so a
/// cached entry is served indefinitely once written and is only cleared by
/// [`TableSchemaCacheRepository::invalidate`], which backs an explicit
/// user-facing "refresh schema" action; there is no background expiry.
pub struct TableSchemaCacheRepository<'a> {
    store: &'a mut PersistentStore,
}

impl TableSchemaCacheRepository<'_> {
    /// Reads the cached schema for one table, or `None` on a cache miss.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored row is corrupt.
    pub fn read(
        &self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<Option<CachedTableSchema>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT columns_json, stats_json, indexes_json FROM table_schema_cache
                 WHERE profile_id = ?1 AND database_name = ?2 AND table_name = ?3",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query((profile_id.as_str(), database_name, table_name))
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(cached_table_schema_from_row)
            .transpose()
    }

    /// Inserts or replaces the cached schema for one table.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidTableSchemaCache`] when
    /// `database_name` or `table_name` is invalid, or a redacted error when
    /// the write cannot be completed.
    pub fn write(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
        schema: &CachedTableSchema,
    ) -> Result<(), PersistenceError> {
        validate_recent_database_name(database_name)
            .map_err(|_| PersistenceError::InvalidTableSchemaCache)?;
        validate_table_browse_table_name(table_name)
            .map_err(|_| PersistenceError::InvalidTableSchemaCache)?;
        let columns_json = encode_cached_columns(&schema.columns);
        let stats_json = schema.stats.as_ref().map(encode_cached_table_stats);
        let indexes_json = encode_cached_table_indexes(&schema.indexes);
        self.store
            .connection
            .execute(
                "INSERT INTO table_schema_cache(
                    profile_id, database_name, table_name,
                    columns_json, stats_json, indexes_json, cached_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(profile_id, database_name, table_name) DO UPDATE SET
                    columns_json = excluded.columns_json,
                    stats_json = excluded.stats_json,
                    indexes_json = excluded.indexes_json,
                    cached_at = excluded.cached_at",
                (
                    profile_id.as_str(),
                    database_name,
                    table_name,
                    columns_json,
                    stats_json,
                    indexes_json,
                    now_unix_seconds(),
                ),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes the cached entry for one table and reports whether it existed.
    ///
    /// This backs the user-facing explicit "refresh schema" action.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM table_schema_cache
                 WHERE profile_id = ?1 AND database_name = ?2 AND table_name = ?3",
                (profile_id.as_str(), database_name, table_name),
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes every cached entry for one profile.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate_profile(
        &mut self,
        profile_id: &ConnectionProfileId,
    ) -> Result<(), PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM table_schema_cache WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes every cached entry for one profile's database.
    ///
    /// Runs after a successful ad-hoc write statement, which may have
    /// changed any table in the database without naming it in a parseable
    /// way.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate_database(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
    ) -> Result<(), PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM table_schema_cache WHERE profile_id = ?1 AND database_name = ?2",
                (profile_id.as_str(), database_name),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }
}

/// A cached, bounded database-name catalog for one connection profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedDatabaseCatalog {
    pub databases: Vec<String>,
    pub has_more: bool,
}

/// Typed repository for the durable per-profile database-name catalog cache.
///
/// The cluster's database catalog changes rarely during a development
/// session, so a cached entry is served indefinitely once written and is
/// only cleared by an explicit user-facing "refresh" action (which
/// overwrites it via [`DatabaseCatalogCacheRepository::write`]) or by
/// [`DatabaseCatalogCacheRepository::invalidate_profile`] on profile edit;
/// there is no background expiry.
pub struct DatabaseCatalogCacheRepository<'a> {
    store: &'a mut PersistentStore,
}

impl DatabaseCatalogCacheRepository<'_> {
    /// Reads the cached database catalog for one profile, or `None` on a cache miss.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored row is corrupt.
    pub fn read(
        &self,
        profile_id: &ConnectionProfileId,
    ) -> Result<Option<CachedDatabaseCatalog>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT databases_json, has_more FROM database_catalog_cache WHERE profile_id = ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([profile_id.as_str()])
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(|row| {
                let databases_json: String =
                    row.get(0).map_err(PersistenceError::OperationFailed)?;
                let has_more: bool = row.get(1).map_err(PersistenceError::OperationFailed)?;
                let databases = decode_string_list(&databases_json)
                    .map_err(|JsonSyntaxError| PersistenceError::InvalidDatabaseCatalogCache)?;
                Ok(CachedDatabaseCatalog {
                    databases,
                    has_more,
                })
            })
            .transpose()
    }

    /// Inserts or replaces the cached database catalog for one profile.
    ///
    /// # Errors
    /// Returns a redacted error when the write cannot be completed.
    pub fn write(
        &mut self,
        profile_id: &ConnectionProfileId,
        databases: &[String],
        has_more: bool,
    ) -> Result<(), PersistenceError> {
        let databases_json = encode_string_list(databases);
        self.store
            .connection
            .execute(
                "INSERT INTO database_catalog_cache(profile_id, databases_json, has_more, cached_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(profile_id) DO UPDATE SET
                    databases_json = excluded.databases_json,
                    has_more = excluded.has_more,
                    cached_at = excluded.cached_at",
                (
                    profile_id.as_str(),
                    databases_json,
                    has_more,
                    now_unix_seconds(),
                ),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes the cached catalog for one profile and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate(
        &mut self,
        profile_id: &ConnectionProfileId,
    ) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM database_catalog_cache WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes the cached catalog for one profile.
    ///
    /// This backs invalidation on profile edit, alongside the other durable caches.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate_profile(
        &mut self,
        profile_id: &ConnectionProfileId,
    ) -> Result<(), PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM database_catalog_cache WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }
}

/// A cached, bounded table-name catalog for one database within a profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedTableCatalog {
    pub tables: Vec<String>,
    pub has_more: bool,
}

/// Typed repository for the durable per-database table-name catalog cache.
///
/// A tenant database's table set changes rarely during a development
/// session, so a cached entry is served indefinitely once written and is
/// only cleared by an explicit user-facing "refresh" action (which
/// overwrites it via [`TableCatalogCacheRepository::write`]) or by
/// [`TableCatalogCacheRepository::invalidate_profile`] on profile edit;
/// there is no background expiry.
pub struct TableCatalogCacheRepository<'a> {
    store: &'a mut PersistentStore,
}

impl TableCatalogCacheRepository<'_> {
    /// Reads the cached table catalog for one database, or `None` on a cache miss.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or the stored row is corrupt.
    pub fn read(
        &self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
    ) -> Result<Option<CachedTableCatalog>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT tables_json, has_more FROM table_catalog_cache
                 WHERE profile_id = ?1 AND database_name = ?2",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query((profile_id.as_str(), database_name))
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(|row| {
                let tables_json: String = row.get(0).map_err(PersistenceError::OperationFailed)?;
                let has_more: bool = row.get(1).map_err(PersistenceError::OperationFailed)?;
                let tables = decode_string_list(&tables_json)
                    .map_err(|JsonSyntaxError| PersistenceError::InvalidTableCatalogCache)?;
                Ok(CachedTableCatalog { tables, has_more })
            })
            .transpose()
    }

    /// Inserts or replaces the cached table catalog for one database.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidTableCatalogCache`] when
    /// `database_name` is invalid, or a redacted error when the write cannot
    /// be completed.
    pub fn write(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        tables: &[String],
        has_more: bool,
    ) -> Result<(), PersistenceError> {
        validate_recent_database_name(database_name)
            .map_err(|_| PersistenceError::InvalidTableCatalogCache)?;
        let tables_json = encode_string_list(tables);
        self.store
            .connection
            .execute(
                "INSERT INTO table_catalog_cache(
                    profile_id, database_name, tables_json, has_more, cached_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(profile_id, database_name) DO UPDATE SET
                    tables_json = excluded.tables_json,
                    has_more = excluded.has_more,
                    cached_at = excluded.cached_at",
                (
                    profile_id.as_str(),
                    database_name,
                    tables_json,
                    has_more,
                    now_unix_seconds(),
                ),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes the cached entry for one database and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
    ) -> Result<bool, PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM table_catalog_cache WHERE profile_id = ?1 AND database_name = ?2",
                (profile_id.as_str(), database_name),
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Deletes every cached entry for one profile.
    ///
    /// This backs invalidation on profile edit, alongside the other durable caches.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn invalidate_profile(
        &mut self,
        profile_id: &ConnectionProfileId,
    ) -> Result<(), PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM table_catalog_cache WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }
}

/// Fixed usage-event kinds. The store records events plus small integer
/// buckets and analyst-approved context: profile/database/table names, the
/// effective sort column and whether it is indexed, limit/offset magnitudes,
/// and per-filter column/operator descriptors (never filter values, cell
/// values, credentials, hosts, or ports). Raw SQL text is stored only while
/// the temporary FFI analysis flag is enabled.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UsageEventKind {
    BrowsePage,
    TableOpen,
    FilterApply,
    FilterClear,
    SortApply,
    SessionProbe,
    SessionRestore,
    InspectorOpen,
    QueryRun,
    SessionSummary,
}

impl UsageEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::BrowsePage => "browse_page",
            Self::TableOpen => "table_open",
            Self::FilterApply => "filter_apply",
            Self::FilterClear => "filter_clear",
            Self::SortApply => "sort_apply",
            Self::SessionProbe => "session_probe",
            Self::SessionRestore => "session_restore",
            Self::InspectorOpen => "inspector_open",
            Self::QueryRun => "query_run",
            Self::SessionSummary => "session_summary",
        }
    }

    fn from_storage(value: &str) -> Option<Self> {
        match value {
            "browse_page" => Some(Self::BrowsePage),
            "table_open" => Some(Self::TableOpen),
            "filter_apply" => Some(Self::FilterApply),
            "filter_clear" => Some(Self::FilterClear),
            "sort_apply" => Some(Self::SortApply),
            "session_probe" => Some(Self::SessionProbe),
            "session_restore" => Some(Self::SessionRestore),
            "inspector_open" => Some(Self::InspectorOpen),
            "query_run" => Some(Self::QueryRun),
            "session_summary" => Some(Self::SessionSummary),
            _ => None,
        }
    }
}

/// One usage event: a fixed kind plus optional integer buckets and
/// analyst-approved context.
///
/// `offset_bucket` is 0 for the first page, 1 for page 2, 2 for deeper
/// pages. `page_size` is one of the closed page-size presets. Names identify
/// the profile/database/table under investigation; `sort_column` is the
/// effective sort with `sort_indexed` telling whether that column carries an
/// index; `limit_value`/`offset_value` are the raw page magnitudes;
/// `filter_summary` is a JSON list of per-filter column/operator descriptors
/// with no values; `sql_text` holds the rendered query only while the
/// temporary analysis flag is enabled. Raw offsets, names, values, and
/// endpoints are never representable in this type beyond these fields, and
/// credentials, hosts, ports, filter values, and cell values are never
/// representable at all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageEvent {
    pub recorded_at: i64,
    pub kind: UsageEventKind,
    pub offset_bucket: Option<u8>,
    pub page_size: Option<u32>,
    pub filter_count: Option<u32>,
    pub has_explicit_sort: Option<bool>,
    pub refresh: Option<bool>,
    pub cache_hit: Option<bool>,
    pub tab_count: Option<u32>,
    pub duration_ms: Option<u64>,
    pub profile_name: Option<String>,
    pub database_name: Option<String>,
    pub table_name: Option<String>,
    pub sort_column: Option<String>,
    pub sort_indexed: Option<bool>,
    pub limit_value: Option<u64>,
    pub offset_value: Option<u64>,
    pub filter_summary: Option<String>,
    pub sql_text: Option<String>,
}

impl UsageEvent {
    /// Minimal event carrying only a kind and timestamp.
    #[must_use]
    pub fn minimal(recorded_at: i64, kind: UsageEventKind) -> Self {
        Self {
            recorded_at,
            kind,
            offset_bucket: None,
            page_size: None,
            filter_count: None,
            has_explicit_sort: None,
            refresh: None,
            cache_hit: None,
            tab_count: None,
            duration_ms: None,
            profile_name: None,
            database_name: None,
            table_name: None,
            sort_column: None,
            sort_indexed: None,
            limit_value: None,
            offset_value: None,
            filter_summary: None,
            sql_text: None,
        }
    }

    fn validate(&self) -> Result<(), PersistenceError> {
        let valid = self.recorded_at >= 0
            && self.offset_bucket.map_or(true, |bucket| bucket <= 2)
            && self
                .page_size
                .map_or(true, |size| ALLOWED_DEFAULT_PAGE_SIZES.contains(&size))
            && self.filter_count.map_or(true, |count| count <= 256)
            && self.tab_count.map_or(true, |count| count <= 64)
            && self
                .duration_ms
                .map_or(true, |duration| duration <= 3_600_000)
            && self.profile_name.as_deref().map_or(true, |name| {
                !name.is_empty() && name.len() <= 256 && !name.contains('\0')
            })
            && self.database_name.as_deref().map_or(true, |name| {
                !name.is_empty() && name.len() <= 64 && !name.contains('\0')
            })
            && self.table_name.as_deref().map_or(true, |name| {
                !name.is_empty() && name.len() <= 64 && !name.contains('\0')
            })
            && self.sort_column.as_deref().map_or(true, |name| {
                !name.is_empty() && name.len() <= 64 && !name.contains('\0')
            })
            && self.limit_value.map_or(true, |limit| limit <= 100_000)
            && self.filter_summary.as_deref().map_or(true, |summary| {
                summary.len() <= 4096 && !summary.contains('\0')
            })
            && self
                .sql_text
                .as_deref()
                .map_or(true, |sql| sql.len() <= 8192 && !sql.contains('\0'));
        if valid {
            Ok(())
        } else {
            Err(PersistenceError::InvalidUsageEvent)
        }
    }
}

/// Outcome of one idle-only retention pass over the usage-event store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsagePruneStats {
    pub deleted_by_age: u64,
    pub deleted_by_size: u64,
    pub bytes_reclaimed_estimate: u64,
}

/// One flow's event count since a cutoff, for the usage report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageFlowCount {
    pub kind: UsageEventKind,
    pub count: u64,
}

/// Typed repository for the bounded, privacy-safe usage-event store.
///
/// Events accumulate in bounded batches and are pruned by the idle-only
/// cleanup task to at most [`MAX_USAGE_EVENT_AGE_DAYS`] days and at most
/// [`MAX_USAGE_EVENTS_BYTES`] bytes (enforced via [`MAX_USAGE_EVENT_ROWS`]).
/// No other durable data cache may be added through this repository.
pub struct UsageEventRepository<'a> {
    store: &'a mut PersistentStore,
}

impl UsageEventRepository<'_> {
    /// Appends one batch of validated events atomically.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidUsageEvent`] when any event carries
    /// an out-of-range bucket, or a redacted error when the write fails.
    pub fn record_batch(&mut self, events: &[UsageEvent]) -> Result<usize, PersistenceError> {
        for event in events {
            event.validate()?;
        }
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        for event in events {
            transaction
                .prepare_cached(
                    "INSERT INTO usage_events(
                        recorded_at, event_kind, offset_bucket, page_size,
                        filter_count, has_explicit_sort, refresh, cache_hit,
                        tab_count, duration_ms, profile_name, database_name,
                        table_name, sort_column, sort_indexed, limit_value,
                        offset_value, filter_summary, sql_text
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                               ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                )
                .and_then(|mut statement| {
                    statement.execute(rusqlite::params![
                        event.recorded_at,
                        event.kind.as_str(),
                        event.offset_bucket.map(i64::from),
                        event.page_size.map(i64::from),
                        event.filter_count.map(i64::from),
                        event.has_explicit_sort.map(i64::from),
                        event.refresh.map(i64::from),
                        event.cache_hit.map(i64::from),
                        event.tab_count.map(i64::from),
                        event
                            .duration_ms
                            .map(|duration| i64::try_from(duration).unwrap_or(i64::MAX)),
                        event.profile_name.clone(),
                        event.database_name.clone(),
                        event.table_name.clone(),
                        event.sort_column.clone(),
                        event.sort_indexed.map(i64::from),
                        event
                            .limit_value
                            .map(|limit| i64::try_from(limit).unwrap_or(i64::MAX)),
                        event
                            .offset_value
                            .map(|offset| i64::try_from(offset).unwrap_or(i64::MAX)),
                        event.filter_summary.clone(),
                        event.sql_text.clone(),
                    ])
                })
                .map_err(PersistenceError::OperationFailed)?;
        }
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(events.len())
    }

    /// Counts events per kind since `since_unix_seconds`, most frequent first.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn flow_counts(
        &self,
        since_unix_seconds: i64,
    ) -> Result<Vec<UsageFlowCount>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT event_kind, COUNT(*) FROM usage_events
                 WHERE recorded_at >= ?1
                 GROUP BY event_kind ORDER BY COUNT(*) DESC, event_kind ASC",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let counts = statement
            .query_map([since_unix_seconds], |row| {
                let kind: String = row.get(0)?;
                let count: u64 = row.get(1)?;
                Ok((kind, count))
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        counts
            .into_iter()
            .map(|(kind, count)| match UsageEventKind::from_storage(&kind) {
                Some(kind) => Ok(UsageFlowCount { kind, count }),
                None => Err(PersistenceError::InvalidUsageEvent),
            })
            .collect()
    }

    /// Counts `browse_page` events per offset bucket since a cutoff.
    ///
    /// Returns `(offset_bucket, count)` rows for buckets 0 (first page),
    /// 1 (page 2), and 2 (deeper). Missing buckets have zero browses.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn offset_histogram(
        &self,
        since_unix_seconds: i64,
    ) -> Result<Vec<(u8, u64)>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT offset_bucket, COUNT(*) FROM usage_events
                 WHERE event_kind = 'browse_page' AND recorded_at >= ?1
                 GROUP BY offset_bucket ORDER BY offset_bucket ASC",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let buckets = statement
            .query_map([since_unix_seconds], |row| {
                let bucket: u8 = row.get(0)?;
                let count: u64 = row.get(1)?;
                Ok((bucket, count))
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(buckets)
    }

    /// Counts cache hits and total events for one kind since a cutoff.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn cache_hit_rate(
        &self,
        kind: UsageEventKind,
        since_unix_seconds: i64,
    ) -> Result<(u64, u64), PersistenceError> {
        let (hits, total): (u64, u64) = self
            .store
            .connection
            .query_row(
                "SELECT COUNT(CASE WHEN cache_hit = 1 THEN 1 END), COUNT(*)
                 FROM usage_events WHERE event_kind = ?1 AND recorded_at >= ?2",
                (kind.as_str(), since_unix_seconds),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(PersistenceError::OperationFailed)?;
        Ok((hits, total))
    }

    /// Returns the newest events, most recent first, bounded by `limit`
    /// (capped at 5,000 rows). Backs debugging and test verification that
    /// only approved fields reach durable storage.
    ///
    /// # Errors
    /// Returns a redacted error when the query fails or a stored row is corrupt.
    pub fn recent_events(&self, limit: u32) -> Result<Vec<UsageEvent>, PersistenceError> {
        let limit = i64::from(limit.min(5000));
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT recorded_at, event_kind, offset_bucket, page_size,
                    filter_count, has_explicit_sort, refresh, cache_hit,
                    tab_count, duration_ms, profile_name, database_name,
                    table_name, sort_column, sort_indexed, limit_value,
                    offset_value, filter_summary, sql_text
                 FROM usage_events ORDER BY id DESC LIMIT ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let events = statement
            .query_map([limit], usage_event_from_row)
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(events)
    }

    /// Returns the number of stored usage events.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn row_count(&self) -> Result<u64, PersistenceError> {
        self.store
            .connection
            .query_row("SELECT COUNT(*) FROM usage_events", [], |row| row.get(0))
            .map_err(PersistenceError::OperationFailed)
    }

    /// Estimates the usage table's bytes from row structure plus stored text.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn estimated_bytes(&self) -> Result<u64, PersistenceError> {
        let (rows, text_bytes) = self.usage_event_footprint()?;
        Ok(usage_event_estimated_bytes(rows, text_bytes))
    }

    /// Measures the table once as `(rows, stored text bytes)`.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    fn usage_event_footprint(&self) -> Result<(u64, u64), PersistenceError> {
        let (rows, text_bytes): (i64, i64) = self
            .store
            .connection
            .query_row(
                &format!(
                    "SELECT COUNT(*), COALESCE(SUM({USAGE_EVENT_TEXT_BYTES_SQL}), 0)
                 FROM usage_events"
                ),
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(PersistenceError::OperationFailed)?;
        Ok((
            u64::try_from(rows).unwrap_or(0),
            u64::try_from(text_bytes).unwrap_or(0),
        ))
    }

    /// Deletes the `limit` oldest rows and reports `(rows removed, text bytes
    /// those rows contributed)` so callers can keep an exact running estimate
    /// without rescanning the table.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    fn delete_oldest_usage_events(&self, limit: i64) -> Result<(u64, u64), PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(&format!(
                "DELETE FROM usage_events WHERE id IN (
                     SELECT id FROM usage_events ORDER BY id ASC LIMIT ?1
                 )
                 RETURNING {USAGE_EVENT_TEXT_BYTES_SQL}"
            ))
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([limit])
            .map_err(PersistenceError::OperationFailed)?;
        let mut deleted = 0u64;
        let mut text_bytes = 0u64;
        while let Some(row) = rows.next().map_err(PersistenceError::OperationFailed)? {
            let row_bytes: i64 = row.get(0).map_err(PersistenceError::OperationFailed)?;
            deleted = deleted.saturating_add(1);
            text_bytes = text_bytes.saturating_add(u64::try_from(row_bytes).unwrap_or(0));
        }
        Ok((deleted, text_bytes))
    }

    /// Deletes events older than `cutoff_unix_seconds` and reports rows removed.
    ///
    /// # Errors
    /// Returns a redacted error when the deletion cannot be completed.
    pub fn prune_older_than(&mut self, cutoff_unix_seconds: i64) -> Result<u64, PersistenceError> {
        self.store
            .connection
            .execute(
                "DELETE FROM usage_events WHERE recorded_at < ?1",
                [cutoff_unix_seconds],
            )
            .map(|changed| u64::try_from(changed).unwrap_or(u64::MAX))
            .map_err(PersistenceError::OperationFailed)
    }

    /// Enforces the 90-day age cap and the 20 MiB size cap, oldest rows
    /// first. The size check uses measured text bytes plus a conservative
    /// per-row estimate, so wide rows from the temporary raw-SQL analysis
    /// flag cannot push the table past the budget. The table is measured once
    /// and every prune pass subtracts the text bytes it reclaimed, which keeps
    /// the estimate exact without rescanning the table per pass. Runs only
    /// from the idle-only cleanup task, never on the query path.
    ///
    /// # Errors
    /// Returns a redacted error when retention cannot be enforced.
    pub fn enforce_retention(
        &mut self,
        now_unix_seconds: i64,
    ) -> Result<UsagePruneStats, PersistenceError> {
        let age_cutoff = now_unix_seconds.saturating_sub(MAX_USAGE_EVENT_AGE_DAYS * 86_400);
        let deleted_by_age = self.prune_older_than(age_cutoff)?;
        let budget = u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(u64::MAX);
        let (mut rows, mut text_bytes) = self.usage_event_footprint()?;
        let mut deleted_by_size = 0u64;

        let row_overflow = i64::try_from(rows)
            .unwrap_or(i64::MAX)
            .saturating_sub(MAX_USAGE_EVENT_ROWS);
        if row_overflow > 0 {
            let (deleted, reclaimed) = self.delete_oldest_usage_events(row_overflow)?;
            deleted_by_size = deleted_by_size.saturating_add(deleted);
            rows = rows.saturating_sub(deleted);
            text_bytes = text_bytes.saturating_sub(reclaimed);
        }

        for _ in 0..USAGE_EVENT_PRUNE_MAX_PASSES {
            if usage_event_estimated_bytes(rows, text_bytes) <= budget {
                break;
            }
            let (deleted, reclaimed) =
                self.delete_oldest_usage_events(USAGE_EVENT_PRUNE_BATCH_ROWS)?;
            deleted_by_size = deleted_by_size.saturating_add(deleted);
            if deleted == 0 {
                break;
            }
            rows = rows.saturating_sub(deleted);
            text_bytes = text_bytes.saturating_sub(reclaimed);
        }

        let deleted = deleted_by_age.saturating_add(deleted_by_size);
        let bytes_reclaimed_estimate =
            deleted.saturating_mul(u64::try_from(USAGE_EVENT_ESTIMATED_ROW_BYTES).unwrap_or(0));
        Ok(UsagePruneStats {
            deleted_by_age,
            deleted_by_size,
            bytes_reclaimed_estimate,
        })
    }
}

impl PersistentStore {
    /// Creates a typed repository for the bounded usage-event store.
    #[must_use]
    pub const fn usage_events(&mut self) -> UsageEventRepository<'_> {
        UsageEventRepository { store: self }
    }

    /// Creates a typed repository for user-authored pinned tables.
    #[must_use]
    pub const fn pinned_tables(&mut self) -> PinnedTableRepository<'_> {
        PinnedTableRepository { store: self }
    }

    /// Creates a typed repository for user-authored saved SQL snippets.
    #[must_use]
    pub const fn saved_snippets(&mut self) -> SavedSnippetRepository<'_> {
        SavedSnippetRepository { store: self }
    }

    /// Creates a typed repository for Rune-only connection color tags.
    #[must_use]
    pub const fn connection_color_tags(&mut self) -> ConnectionColorTagRepository<'_> {
        ConnectionColorTagRepository { store: self }
    }

    /// Creates a typed repository for display-only connection environment labels.
    #[must_use]
    pub const fn connection_environments(&mut self) -> ConnectionEnvironmentRepository<'_> {
        ConnectionEnvironmentRepository { store: self }
    }
}

/// Combines a row count and its measured text bytes into the size estimate the
/// usage-event budget is enforced against.
fn usage_event_estimated_bytes(rows: u64, text_bytes: u64) -> u64 {
    rows.saturating_mul(u64::try_from(USAGE_EVENT_ESTIMATED_ROW_BYTES).unwrap_or(0))
        .saturating_add(text_bytes)
}

fn usage_kind_from_storage(value: &str) -> Result<UsageEventKind, rusqlite::Error> {
    UsageEventKind::from_storage(value).ok_or(rusqlite::Error::InvalidQuery)
}

fn usage_event_from_row(row: &rusqlite::Row<'_>) -> Result<UsageEvent, rusqlite::Error> {
    let page_size: Option<i64> = row.get(3)?;
    let filter_count: Option<i64> = row.get(4)?;
    let has_explicit_sort: Option<i64> = row.get(5)?;
    let refresh: Option<i64> = row.get(6)?;
    let cache_hit: Option<i64> = row.get(7)?;
    let tab_count: Option<i64> = row.get(8)?;
    let duration_ms: Option<i64> = row.get(9)?;
    let sort_indexed: Option<i64> = row.get(14)?;
    let limit_value: Option<i64> = row.get(15)?;
    let offset_value: Option<i64> = row.get(16)?;
    Ok(UsageEvent {
        recorded_at: row.get(0)?,
        kind: usage_kind_from_storage(row.get::<_, String>(1)?.as_str())?,
        offset_bucket: row.get(2)?,
        page_size: page_size.map(|size| u32::try_from(size).unwrap_or(u32::MAX)),
        filter_count: filter_count.map(|count| u32::try_from(count).unwrap_or(u32::MAX)),
        has_explicit_sort: has_explicit_sort.map(|flag| flag != 0),
        refresh: refresh.map(|flag| flag != 0),
        cache_hit: cache_hit.map(|flag| flag != 0),
        tab_count: tab_count.map(|count| u32::try_from(count).unwrap_or(u32::MAX)),
        duration_ms: duration_ms.map(|duration| u64::try_from(duration).unwrap_or(u64::MAX)),
        profile_name: row.get(10)?,
        database_name: row.get(11)?,
        table_name: row.get(12)?,
        sort_column: row.get(13)?,
        sort_indexed: sort_indexed.map(|flag| flag != 0),
        limit_value: limit_value.map(|limit| u64::try_from(limit).unwrap_or(u64::MAX)),
        offset_value: offset_value.map(|offset| u64::try_from(offset).unwrap_or(u64::MAX)),
        filter_summary: row.get(17)?,
        sql_text: row.get(18)?,
    })
}

fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
        })
}

fn validate_table_browse_table_name(table_name: &str) -> Result<(), PersistenceError> {
    if table_name.is_empty()
        || table_name.len() > 64
        || table_name.contains('\0')
        || table_name.trim() != table_name
    {
        Err(PersistenceError::InvalidTableBrowsePreference)
    } else {
        Ok(())
    }
}

fn table_browse_preference_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<TableBrowsePreference, PersistenceError> {
    let filters_json: String = row.get(0).map_err(PersistenceError::OperationFailed)?;
    let sort_column: Option<String> = row.get(1).map_err(PersistenceError::OperationFailed)?;
    let sort_direction: Option<String> = row.get(2).map_err(PersistenceError::OperationFailed)?;
    let filters = decode_table_filters(&filters_json)?;
    let sort = match (sort_column, sort_direction) {
        (Some(column), Some(direction)) => Some(TableSort {
            column,
            direction: sort_direction_from_storage(&direction)
                .map_err(|_| PersistenceError::InvalidTableBrowsePreference)?,
        }),
        (None, None) => None,
        _ => return Err(PersistenceError::InvalidTableBrowsePreference),
    };
    Ok(TableBrowsePreference::new(filters, sort))
}

fn sort_direction_to_storage(value: SortDirection) -> &'static str {
    match value {
        SortDirection::Ascending => "ascending",
        SortDirection::Descending => "descending",
    }
}

fn sort_direction_from_storage(value: &str) -> Result<SortDirection, rusqlite::Error> {
    match value {
        "ascending" => Ok(SortDirection::Ascending),
        "descending" => Ok(SortDirection::Descending),
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

fn encode_default_sort(sort: &TableSort) -> String {
    format!(
        "{}\u{1}{}",
        sort_direction_to_storage(sort.direction),
        sort.column
    )
}

fn decode_default_sort(value: &str) -> Result<TableSort, PersistenceError> {
    let (direction, column) = value
        .split_once('\u{1}')
        .ok_or(PersistenceError::InvalidDefaultSort)?;
    Ok(TableSort {
        column: column.to_owned(),
        direction: sort_direction_from_storage(direction)
            .map_err(|_| PersistenceError::InvalidDefaultSort)?,
    })
}

fn filter_operator_to_storage(value: FilterOperator) -> &'static str {
    match value {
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

fn filter_operator_from_storage(value: &str) -> Option<FilterOperator> {
    match value {
        "contains" => Some(FilterOperator::Contains),
        "does_not_contain" => Some(FilterOperator::DoesNotContain),
        "starts_with" => Some(FilterOperator::StartsWith),
        "does_not_start_with" => Some(FilterOperator::DoesNotStartWith),
        "ends_with" => Some(FilterOperator::EndsWith),
        "does_not_end_with" => Some(FilterOperator::DoesNotEndWith),
        "matches_regex" => Some(FilterOperator::MatchesRegex),
        "does_not_match_regex" => Some(FilterOperator::DoesNotMatchRegex),
        "equal" => Some(FilterOperator::Equal),
        "not_equal" => Some(FilterOperator::NotEqual),
        "in" => Some(FilterOperator::In),
        "not_in" => Some(FilterOperator::NotIn),
        "greater_than" => Some(FilterOperator::GreaterThan),
        "greater_or_equal" => Some(FilterOperator::GreaterOrEqual),
        "less_than" => Some(FilterOperator::LessThan),
        "less_or_equal" => Some(FilterOperator::LessOrEqual),
        "between" => Some(FilterOperator::Between),
        "not_between" => Some(FilterOperator::NotBetween),
        "is_empty" => Some(FilterOperator::IsEmpty),
        "is_not_empty" => Some(FilterOperator::IsNotEmpty),
        "is_true" => Some(FilterOperator::IsTrue),
        "is_false" => Some(FilterOperator::IsFalse),
        "json_contains" => Some(FilterOperator::JsonContains),
        "json_does_not_contain" => Some(FilterOperator::JsonDoesNotContain),
        "has_json_path" => Some(FilterOperator::HasJsonPath),
        "does_not_have_json_path" => Some(FilterOperator::DoesNotHaveJsonPath),
        "is_null" => Some(FilterOperator::IsNull),
        "is_not_null" => Some(FilterOperator::IsNotNull),
        _ => None,
    }
}

fn encode_table_filters(filters: &[TableFilter]) -> String {
    let mut json = String::from("[");
    for (index, filter) in filters.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str("{\"column\":");
        push_json_string(&mut json, &filter.column);
        json.push_str(",\"operator\":");
        push_json_string(&mut json, filter_operator_to_storage(filter.operator));
        json.push_str(",\"value\":");
        match &filter.value {
            Some(value) => push_json_string(&mut json, value),
            None => json.push_str("null"),
        }
        json.push_str(",\"second_value\":");
        match &filter.second_value {
            Some(value) => push_json_string(&mut json, value),
            None => json.push_str("null"),
        }
        json.push('}');
    }
    json.push(']');
    json
}

fn push_json_string(buffer: &mut String, value: &str) {
    buffer.push('"');
    for character in value.chars() {
        match character {
            '"' => buffer.push_str("\\\""),
            '\\' => buffer.push_str("\\\\"),
            '\n' => buffer.push_str("\\n"),
            '\r' => buffer.push_str("\\r"),
            '\t' => buffer.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                let _ = write!(buffer, "\\u{:04x}", u32::from(control));
            }
            other => buffer.push(other),
        }
    }
    buffer.push('"');
}

fn decode_table_filters(json: &str) -> Result<Vec<TableFilter>, PersistenceError> {
    parse_table_filters(json)
        .map_err(|JsonSyntaxError| PersistenceError::InvalidTableBrowsePreference)
}

fn parse_table_filters(json: &str) -> Result<Vec<TableFilter>, JsonSyntaxError> {
    let mut reader = JsonReader::new(json);
    reader.expect('[')?;
    let mut filters = Vec::new();
    if reader.peek_non_whitespace() == Some(']') {
        reader.advance();
        return Ok(filters);
    }
    loop {
        reader.expect('{')?;
        let mut column = None;
        let mut operator = None;
        let mut value = None;
        let mut second_value = None;
        loop {
            let key = reader.read_string()?;
            reader.expect(':')?;
            match key.as_str() {
                "column" => column = Some(reader.read_string()?),
                "operator" => operator = Some(reader.read_string()?),
                "value" => value = reader.read_string_or_null()?,
                "second_value" => second_value = reader.read_string_or_null()?,
                _ => return Err(JsonSyntaxError),
            }
            match reader.peek_non_whitespace() {
                Some(',') => reader.advance(),
                Some('}') => break,
                _ => return Err(JsonSyntaxError),
            }
        }
        reader.expect('}')?;
        let column = column.ok_or(JsonSyntaxError)?;
        let operator = operator.ok_or(JsonSyntaxError)?;
        filters.push(TableFilter {
            column,
            operator: filter_operator_from_storage(&operator).ok_or(JsonSyntaxError)?,
            value,
            second_value,
        });
        match reader.peek_non_whitespace() {
            Some(',') => reader.advance(),
            Some(']') => {
                reader.advance();
                break;
            }
            _ => return Err(JsonSyntaxError),
        }
    }
    Ok(filters)
}

fn encode_cached_columns(columns: &[CachedColumn]) -> String {
    let mut json = String::from("[");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str("{\"name\":");
        push_json_string(&mut json, &column.name);
        json.push_str(",\"data_type\":");
        push_json_string(&mut json, &column.data_type);
        json.push_str(",\"nullable\":");
        json.push_str(if column.nullable { "true" } else { "false" });
        json.push_str(",\"column_key\":");
        push_json_string(&mut json, &column.column_key);
        json.push_str(",\"is_auto_increment\":");
        json.push_str(if column.is_auto_increment {
            "true"
        } else {
            "false"
        });
        json.push('}');
    }
    json.push(']');
    json
}

fn decode_cached_columns(json: &str) -> Result<Vec<CachedColumn>, PersistenceError> {
    parse_cached_columns(json).map_err(|JsonSyntaxError| PersistenceError::InvalidTableSchemaCache)
}

fn cached_table_schema_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<CachedTableSchema, PersistenceError> {
    let columns_json: String = row.get(0).map_err(PersistenceError::OperationFailed)?;
    let stats_json: Option<String> = row.get(1).map_err(PersistenceError::OperationFailed)?;
    let indexes_json: Option<String> = row.get(2).map_err(PersistenceError::OperationFailed)?;
    Ok(CachedTableSchema {
        columns: decode_cached_columns(&columns_json)?,
        stats: stats_json
            .map(|json| decode_cached_table_stats(&json))
            .transpose()?,
        indexes: indexes_json
            .map(|json| decode_cached_table_indexes(&json))
            .transpose()?
            .unwrap_or_default(),
    })
}

fn encode_cached_table_stats(stats: &CachedTableStats) -> String {
    let mut json = String::from("{");
    push_json_optional_string_field(&mut json, "engine", stats.engine.as_ref());
    push_json_optional_string_field(&mut json, "collation", stats.collation.as_ref());
    push_json_optional_string_field(&mut json, "comment", stats.comment.as_ref());
    push_json_optional_u64_field(&mut json, "estimated_rows", stats.estimated_rows);
    push_json_optional_u64_field(&mut json, "data_length", stats.data_length);
    push_json_optional_u64_field(&mut json, "index_length", stats.index_length);
    push_json_optional_string_field(&mut json, "created_at", stats.created_at.as_ref());
    push_json_optional_string_field(&mut json, "updated_at", stats.updated_at.as_ref());
    push_json_optional_u64_field(&mut json, "data_free", stats.data_free);
    push_json_optional_u64_field(&mut json, "avg_row_length", stats.avg_row_length);
    push_json_optional_string_field(&mut json, "row_format", stats.row_format.as_ref());
    push_json_optional_u64_field(&mut json, "auto_increment_next", stats.auto_increment_next);
    push_json_optional_string_field(&mut json, "charset", stats.charset.as_ref());
    json.push('}');
    json
}

fn decode_cached_table_stats(json: &str) -> Result<CachedTableStats, PersistenceError> {
    parse_cached_table_stats(json)
        .map_err(|JsonSyntaxError| PersistenceError::InvalidTableSchemaCache)
}

fn parse_cached_table_stats(json: &str) -> Result<CachedTableStats, JsonSyntaxError> {
    let mut reader = JsonReader::new(json);
    reader.expect('{')?;
    let mut engine = None;
    let mut collation = None;
    let mut comment = None;
    let mut estimated_rows = None;
    let mut data_length = None;
    let mut index_length = None;
    let mut created_at = None;
    let mut updated_at = None;
    let mut data_free = None;
    let mut avg_row_length = None;
    let mut row_format = None;
    let mut auto_increment_next = None;
    let mut charset = None;
    loop {
        let key = reader.read_string()?;
        reader.expect(':')?;
        match key.as_str() {
            "engine" => engine = Some(reader.read_string_or_null()?),
            "collation" => collation = Some(reader.read_string_or_null()?),
            "comment" => comment = Some(reader.read_string_or_null()?),
            "estimated_rows" => estimated_rows = Some(reader.read_u64_or_null()?),
            "data_length" => data_length = Some(reader.read_u64_or_null()?),
            "index_length" => index_length = Some(reader.read_u64_or_null()?),
            "created_at" => created_at = Some(reader.read_string_or_null()?),
            "updated_at" => updated_at = Some(reader.read_string_or_null()?),
            "data_free" => data_free = Some(reader.read_u64_or_null()?),
            "avg_row_length" => avg_row_length = Some(reader.read_u64_or_null()?),
            "row_format" => row_format = Some(reader.read_string_or_null()?),
            "auto_increment_next" => auto_increment_next = Some(reader.read_u64_or_null()?),
            "charset" => charset = Some(reader.read_string_or_null()?),
            _ => return Err(JsonSyntaxError),
        }
        match reader.peek_non_whitespace() {
            Some(',') => reader.advance(),
            Some('}') => break,
            _ => return Err(JsonSyntaxError),
        }
    }
    reader.expect('}')?;
    Ok(CachedTableStats {
        engine: engine.ok_or(JsonSyntaxError)?,
        collation: collation.ok_or(JsonSyntaxError)?,
        comment: comment.ok_or(JsonSyntaxError)?,
        estimated_rows: estimated_rows.ok_or(JsonSyntaxError)?,
        data_length: data_length.ok_or(JsonSyntaxError)?,
        index_length: index_length.ok_or(JsonSyntaxError)?,
        created_at: created_at.ok_or(JsonSyntaxError)?,
        updated_at: updated_at.ok_or(JsonSyntaxError)?,
        data_free: data_free.ok_or(JsonSyntaxError)?,
        avg_row_length: avg_row_length.ok_or(JsonSyntaxError)?,
        row_format: row_format.ok_or(JsonSyntaxError)?,
        auto_increment_next: auto_increment_next.ok_or(JsonSyntaxError)?,
        charset: charset.ok_or(JsonSyntaxError)?,
    })
}

fn encode_cached_table_indexes(indexes: &[CachedTableIndex]) -> String {
    let mut json = String::from("[");
    for (index_position, index) in indexes.iter().enumerate() {
        if index_position > 0 {
            json.push(',');
        }
        json.push_str("{\"name\":");
        push_json_string(&mut json, &index.name);
        json.push_str(",\"columns\":");
        json.push_str(&encode_string_list(&index.columns));
        json.push_str(",\"is_unique\":");
        json.push_str(if index.is_unique { "true" } else { "false" });
        json.push_str(",\"is_primary\":");
        json.push_str(if index.is_primary { "true" } else { "false" });
        json.push_str(",\"index_type\":");
        push_json_string(&mut json, &index.index_type);
        json.push_str(",\"cardinality\":");
        match index.cardinality {
            Some(cardinality) => json.push_str(&cardinality.to_string()),
            None => json.push_str("null"),
        }
        json.push('}');
    }
    json.push(']');
    json
}

fn decode_cached_table_indexes(json: &str) -> Result<Vec<CachedTableIndex>, PersistenceError> {
    parse_cached_table_indexes(json)
        .map_err(|JsonSyntaxError| PersistenceError::InvalidTableSchemaCache)
}

fn parse_cached_table_indexes(json: &str) -> Result<Vec<CachedTableIndex>, JsonSyntaxError> {
    let mut reader = JsonReader::new(json);
    reader.expect('[')?;
    let mut indexes = Vec::new();
    if reader.peek_non_whitespace() == Some(']') {
        reader.advance();
        return Ok(indexes);
    }
    loop {
        reader.expect('{')?;
        let mut name = None;
        let mut columns = None;
        let mut is_unique = None;
        let mut is_primary = None;
        let mut index_type = None;
        let mut cardinality = None;
        loop {
            let key = reader.read_string()?;
            reader.expect(':')?;
            match key.as_str() {
                "name" => name = Some(reader.read_string()?),
                "columns" => columns = Some(reader.read_string_list()?),
                "is_unique" => is_unique = Some(reader.read_bool()?),
                "is_primary" => is_primary = Some(reader.read_bool()?),
                "index_type" => index_type = Some(reader.read_string()?),
                "cardinality" => cardinality = Some(reader.read_u64_or_null()?),
                _ => return Err(JsonSyntaxError),
            }
            match reader.peek_non_whitespace() {
                Some(',') => reader.advance(),
                Some('}') => break,
                _ => return Err(JsonSyntaxError),
            }
        }
        reader.expect('}')?;
        indexes.push(CachedTableIndex {
            name: name.ok_or(JsonSyntaxError)?,
            columns: columns.ok_or(JsonSyntaxError)?,
            is_unique: is_unique.ok_or(JsonSyntaxError)?,
            is_primary: is_primary.ok_or(JsonSyntaxError)?,
            index_type: index_type.ok_or(JsonSyntaxError)?,
            cardinality: cardinality.ok_or(JsonSyntaxError)?,
        });
        match reader.peek_non_whitespace() {
            Some(',') => reader.advance(),
            Some(']') => {
                reader.advance();
                break;
            }
            _ => return Err(JsonSyntaxError),
        }
    }
    Ok(indexes)
}

fn push_json_optional_string_field(json: &mut String, key: &str, value: Option<&String>) {
    if !json.ends_with('{') {
        json.push(',');
    }
    json.push('"');
    json.push_str(key);
    json.push_str("\":");
    match value {
        Some(value) => push_json_string(json, value),
        None => json.push_str("null"),
    }
}

fn push_json_optional_u64_field(json: &mut String, key: &str, value: Option<u64>) {
    if !json.ends_with('{') {
        json.push(',');
    }
    json.push('"');
    json.push_str(key);
    json.push_str("\":");
    match value {
        Some(value) => json.push_str(&value.to_string()),
        None => json.push_str("null"),
    }
}

fn parse_cached_columns(json: &str) -> Result<Vec<CachedColumn>, JsonSyntaxError> {
    let mut reader = JsonReader::new(json);
    reader.expect('[')?;
    let mut columns = Vec::new();
    if reader.peek_non_whitespace() == Some(']') {
        reader.advance();
        return Ok(columns);
    }
    loop {
        reader.expect('{')?;
        let mut name = None;
        let mut data_type = None;
        let mut nullable = None;
        let mut column_key = None;
        let mut is_auto_increment = None;
        loop {
            let key = reader.read_string()?;
            reader.expect(':')?;
            match key.as_str() {
                "name" => name = Some(reader.read_string()?),
                "data_type" => data_type = Some(reader.read_string()?),
                "nullable" => nullable = Some(reader.read_bool()?),
                "column_key" => column_key = Some(reader.read_string()?),
                "is_auto_increment" => is_auto_increment = Some(reader.read_bool()?),
                _ => return Err(JsonSyntaxError),
            }
            match reader.peek_non_whitespace() {
                Some(',') => reader.advance(),
                Some('}') => break,
                _ => return Err(JsonSyntaxError),
            }
        }
        reader.expect('}')?;
        columns.push(CachedColumn {
            name: name.ok_or(JsonSyntaxError)?,
            data_type: data_type.ok_or(JsonSyntaxError)?,
            nullable: nullable.ok_or(JsonSyntaxError)?,
            column_key: column_key.ok_or(JsonSyntaxError)?,
            is_auto_increment: is_auto_increment.ok_or(JsonSyntaxError)?,
        });
        match reader.peek_non_whitespace() {
            Some(',') => reader.advance(),
            Some(']') => {
                reader.advance();
                break;
            }
            _ => return Err(JsonSyntaxError),
        }
    }
    Ok(columns)
}

fn encode_string_list(values: &[String]) -> String {
    let mut json = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        push_json_string(&mut json, value);
    }
    json.push(']');
    json
}

fn decode_string_list(json: &str) -> Result<Vec<String>, JsonSyntaxError> {
    JsonReader::new(json).read_string_list()
}

/// Marker error for malformed hand-rolled JSON. Callers map this to the
/// `PersistenceError` variant appropriate to what they were decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct JsonSyntaxError;

struct JsonReader<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl<'a> JsonReader<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            chars: input.chars().peekable(),
        }
    }

    fn advance(&mut self) {
        self.chars.next();
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.chars.peek(), Some(character) if character.is_whitespace()) {
            self.chars.next();
        }
    }

    fn peek_non_whitespace(&mut self) -> Option<char> {
        self.skip_whitespace();
        self.chars.peek().copied()
    }

    fn expect(&mut self, expected: char) -> Result<(), JsonSyntaxError> {
        self.skip_whitespace();
        if self.chars.next() == Some(expected) {
            Ok(())
        } else {
            Err(JsonSyntaxError)
        }
    }

    fn read_string(&mut self) -> Result<String, JsonSyntaxError> {
        self.expect('"')?;
        let mut value = String::new();
        loop {
            let character = self.chars.next().ok_or(JsonSyntaxError)?;
            match character {
                '"' => return Ok(value),
                '\\' => value.push(self.read_escape()?),
                other => value.push(other),
            }
        }
    }

    fn read_escape(&mut self) -> Result<char, JsonSyntaxError> {
        let escaped = self.chars.next().ok_or(JsonSyntaxError)?;
        match escaped {
            '"' => Ok('"'),
            '\\' => Ok('\\'),
            '/' => Ok('/'),
            'b' => Ok('\u{8}'),
            'f' => Ok('\u{c}'),
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'u' => self.read_unicode_escape(),
            _ => Err(JsonSyntaxError),
        }
    }

    fn read_hex4(&mut self) -> Result<u32, JsonSyntaxError> {
        let mut code_point = 0u32;
        for _ in 0..4 {
            let digit = self
                .chars
                .next()
                .and_then(|character| character.to_digit(16))
                .ok_or(JsonSyntaxError)?;
            code_point = code_point * 16 + digit;
        }
        Ok(code_point)
    }

    fn read_unicode_escape(&mut self) -> Result<char, JsonSyntaxError> {
        let unit = self.read_hex4()?;
        if (0xD800..=0xDBFF).contains(&unit) {
            if self.chars.next() != Some('\\') || self.chars.next() != Some('u') {
                return Err(JsonSyntaxError);
            }
            let low = self.read_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(JsonSyntaxError);
            }
            let combined = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
            char::from_u32(combined).ok_or(JsonSyntaxError)
        } else {
            char::from_u32(unit).ok_or(JsonSyntaxError)
        }
    }

    fn read_string_or_null(&mut self) -> Result<Option<String>, JsonSyntaxError> {
        if self.peek_non_whitespace() == Some('n') {
            for expected in ['n', 'u', 'l', 'l'] {
                if self.chars.next() != Some(expected) {
                    return Err(JsonSyntaxError);
                }
            }
            Ok(None)
        } else {
            self.read_string().map(Some)
        }
    }

    fn read_u64_or_null(&mut self) -> Result<Option<u64>, JsonSyntaxError> {
        if self.peek_non_whitespace() == Some('n') {
            for expected in ['n', 'u', 'l', 'l'] {
                if self.chars.next() != Some(expected) {
                    return Err(JsonSyntaxError);
                }
            }
            return Ok(None);
        }
        let mut digits = String::new();
        while matches!(self.chars.peek(), Some(character) if character.is_ascii_digit()) {
            digits.push(self.chars.next().ok_or(JsonSyntaxError)?);
        }
        if digits.is_empty() {
            return Err(JsonSyntaxError);
        }
        digits.parse().map(Some).map_err(|_| JsonSyntaxError)
    }

    fn read_string_list(&mut self) -> Result<Vec<String>, JsonSyntaxError> {
        self.expect('[')?;
        let mut values = Vec::new();
        if self.peek_non_whitespace() == Some(']') {
            self.advance();
            return Ok(values);
        }
        loop {
            values.push(self.read_string()?);
            match self.peek_non_whitespace() {
                Some(',') => self.advance(),
                Some(']') => {
                    self.advance();
                    break;
                }
                _ => return Err(JsonSyntaxError),
            }
        }
        Ok(values)
    }

    fn read_bool(&mut self) -> Result<bool, JsonSyntaxError> {
        match self.peek_non_whitespace() {
            Some('t') => {
                for expected in ['t', 'r', 'u', 'e'] {
                    if self.chars.next() != Some(expected) {
                        return Err(JsonSyntaxError);
                    }
                }
                Ok(true)
            }
            Some('f') => {
                for expected in ['f', 'a', 'l', 's', 'e'] {
                    if self.chars.next() != Some(expected) {
                        return Err(JsonSyntaxError);
                    }
                }
                Ok(false)
            }
            _ => Err(JsonSyntaxError),
        }
    }
}

/// A user-authored pinned table. Pins are durable navigation preferences, not
/// a data cache: they rank first in the palette and the table list.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PinnedTable {
    pub profile_id: ConnectionProfileId,
    pub database_name: String,
    pub table_name: String,
}

/// Typed repository for per-profile/per-database pinned tables.
pub struct PinnedTableRepository<'a> {
    store: &'a mut PersistentStore,
}

impl PinnedTableRepository<'_> {
    /// Pins a table, assigning it the last position in its scope. Repeated pins
    /// of the same triple are a no-op and never change ordering.
    ///
    /// # Errors
    /// Returns a redacted error on invalid names or a failed atomic update.
    pub fn add(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<(), PersistenceError> {
        validate_pinned_table(profile_id, database_name, table_name)?;
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO pinned_tables(profile_id, database_name, table_name, position)
                 VALUES (?1, ?2, ?3, COALESCE((
                     SELECT MAX(position) + 1 FROM pinned_tables
                     WHERE profile_id = ?1 AND database_name = ?2
                 ), 1))
                 ON CONFLICT(profile_id, database_name, table_name) DO NOTHING",
                (profile_id.as_str(), database_name, table_name),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM pinned_tables
                 WHERE profile_id = ?1 AND database_name = ?2
                   AND (profile_id, database_name, table_name) NOT IN (
                       SELECT profile_id, database_name, table_name FROM pinned_tables
                       WHERE profile_id = ?1 AND database_name = ?2
                       ORDER BY position DESC, table_name ASC
                       LIMIT ?3
                   )",
                (
                    profile_id.as_str(),
                    database_name,
                    MAX_PINNED_TABLES_PER_SCOPE_SQL,
                ),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Removes a pin and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error on invalid names or a failed deletion.
    pub fn remove(
        &mut self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
        table_name: &str,
    ) -> Result<bool, PersistenceError> {
        validate_pinned_table(profile_id, database_name, table_name)?;
        self.store
            .connection
            .execute(
                "DELETE FROM pinned_tables
                 WHERE profile_id = ?1 AND database_name = ?2 AND table_name = ?3",
                (profile_id.as_str(), database_name, table_name),
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists a scope's pins in explicit (oldest-added-first) order.
    ///
    /// # Errors
    /// Returns a redacted error on invalid names or a failed query.
    pub fn list(
        &self,
        profile_id: &ConnectionProfileId,
        database_name: &str,
    ) -> Result<Vec<PinnedTable>, PersistenceError> {
        validate_pinned_table(profile_id, database_name, "probe")?;
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT profile_id, database_name, table_name FROM pinned_tables
                 WHERE profile_id = ?1 AND database_name = ?2
                 ORDER BY position ASC, table_name ASC LIMIT ?3",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let pins = statement
            .query_map(
                (
                    profile_id.as_str(),
                    database_name,
                    MAX_PINNED_TABLES_PER_SCOPE_SQL,
                ),
                |row| {
                    Ok(PinnedTable {
                        profile_id: ConnectionProfileId::new(row.get::<_, String>(0)?),
                        database_name: row.get(1)?,
                        table_name: row.get(2)?,
                    })
                },
            )
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(pins)
    }
}

fn validate_pinned_table(
    profile_id: &ConnectionProfileId,
    database_name: &str,
    table_name: &str,
) -> Result<(), PersistenceError> {
    let valid_profile = !profile_id.as_str().is_empty()
        && profile_id.as_str().len() <= 128
        && !profile_id.as_str().contains('\0');
    let valid_database = !database_name.is_empty()
        && database_name.len() <= 64
        && !database_name.contains('\0')
        && database_name.trim() == database_name;
    let valid_table = !table_name.is_empty()
        && table_name.len() <= 64
        && !table_name.contains('\0')
        && table_name.trim() == table_name;
    if valid_profile && valid_database && valid_table {
        Ok(())
    } else {
        Err(PersistenceError::InvalidPinnedTable)
    }
}

/// A user-authored saved SQL snippet. Only the name and SQL are stored;
/// keyword/abbreviation binding is intentionally out of scope.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SavedSnippet {
    pub id: String,
    pub name: String,
    pub sql: String,
}

/// Typed repository for saved SQL snippets.
pub struct SavedSnippetRepository<'a> {
    store: &'a mut PersistentStore,
}

impl SavedSnippetRepository<'_> {
    /// Inserts or updates a snippet by stable ID. The original creation time is
    /// preserved so pruning always removes the oldest entries first.
    ///
    /// # Errors
    /// Returns a redacted error on invalid input or a failed atomic update.
    pub fn save(&mut self, id: &str, name: &str, sql: &str) -> Result<(), PersistenceError> {
        validate_saved_snippet(id, name, sql)?;
        let transaction = self
            .store
            .connection
            .transaction()
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "INSERT INTO saved_snippets(snippet_id, name, sql, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(snippet_id) DO UPDATE SET
                     name = excluded.name, sql = excluded.sql",
                (id, name, sql, now_unix_seconds()),
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .execute(
                "DELETE FROM saved_snippets WHERE snippet_id IN (
                     SELECT snippet_id FROM saved_snippets
                     ORDER BY created_at DESC, snippet_id DESC
                     LIMIT -1 OFFSET ?1
                 )",
                [MAX_SAVED_SNIPPETS_SQL],
            )
            .map_err(PersistenceError::OperationFailed)?;
        transaction
            .commit()
            .map_err(PersistenceError::OperationFailed)
    }

    /// Removes a snippet and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error on invalid input or a failed deletion.
    pub fn delete(&mut self, id: &str) -> Result<bool, PersistenceError> {
        validate_snippet_id(id)?;
        self.store
            .connection
            .execute("DELETE FROM saved_snippets WHERE snippet_id = ?1", [id])
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists all snippets in stable name order.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list(&self) -> Result<Vec<SavedSnippet>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT snippet_id, name, sql FROM saved_snippets
                 ORDER BY name ASC, snippet_id ASC LIMIT ?1",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let snippets = statement
            .query_map([MAX_SAVED_SNIPPETS_SQL], |row| {
                Ok(SavedSnippet {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    sql: row.get(2)?,
                })
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(snippets)
    }
}

fn validate_snippet_id(id: &str) -> Result<(), PersistenceError> {
    if !id.is_empty() && id.len() <= 128 && !id.contains('\0') {
        Ok(())
    } else {
        Err(PersistenceError::InvalidSavedSnippet)
    }
}

fn validate_saved_snippet(id: &str, name: &str, sql: &str) -> Result<(), PersistenceError> {
    let valid_name =
        !name.is_empty() && name.len() <= 120 && !name.contains('\0') && name.trim() == name;
    let valid_sql = !sql.is_empty() && sql.len() <= 1_000_000 && !sql.contains('\0');
    if validate_snippet_id(id).is_ok() && valid_name && valid_sql {
        Ok(())
    } else {
        Err(PersistenceError::InvalidSavedSnippet)
    }
}

/// A Rune-only color tag assignment for a connection profile.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ColorTagAssignment {
    pub profile_id: ConnectionProfileId,
    pub color: String,
}

/// Typed repository for Rune-only per-profile color tags.
pub struct ConnectionColorTagRepository<'a> {
    store: &'a mut PersistentStore,
}

impl ConnectionColorTagRepository<'_> {
    /// Sets (or replaces) a profile's color tag.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidColorTag`] for an invalid profile ID
    /// or a color outside [`COLOR_TAG_PALETTE`], or a redacted write error.
    pub fn set(
        &mut self,
        profile_id: &ConnectionProfileId,
        color: &str,
    ) -> Result<(), PersistenceError> {
        validate_color_tag(profile_id, color)?;
        self.store
            .connection
            .execute(
                "INSERT INTO connection_color_tags(profile_id, color) VALUES (?1, ?2)
                 ON CONFLICT(profile_id) DO UPDATE SET color = excluded.color",
                (profile_id.as_str(), color),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Reads a profile's color tag, if one has been set.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidColorTag`] for an invalid profile ID
    /// or a redacted query error.
    pub fn get(
        &self,
        profile_id: &ConnectionProfileId,
    ) -> Result<Option<String>, PersistenceError> {
        validate_color_tag(profile_id, "red")?;
        let mut statement = self
            .store
            .connection
            .prepare_cached("SELECT color FROM connection_color_tags WHERE profile_id = ?1")
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([profile_id.as_str()])
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(|row| {
                row.get::<_, String>(0)
                    .map_err(PersistenceError::OperationFailed)
            })
            .transpose()
    }

    /// Removes a profile's color tag and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error on invalid input or a failed deletion.
    pub fn remove(&mut self, profile_id: &ConnectionProfileId) -> Result<bool, PersistenceError> {
        validate_color_tag(profile_id, "red")?;
        self.store
            .connection
            .execute(
                "DELETE FROM connection_color_tags WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists every assigned color tag in one bounded read for the tab strip.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list_all(&self) -> Result<Vec<ColorTagAssignment>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT profile_id, color FROM connection_color_tags ORDER BY profile_id ASC",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let assignments = statement
            .query_map([], |row| {
                Ok(ColorTagAssignment {
                    profile_id: ConnectionProfileId::new(row.get::<_, String>(0)?),
                    color: row.get(1)?,
                })
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(assignments)
    }
}

/// Returns whether `color` is one of the approved Rune-only palette tokens.
#[must_use]
pub fn is_valid_color_tag(color: &str) -> bool {
    COLOR_TAG_PALETTE.contains(&color)
}

fn validate_color_tag(
    profile_id: &ConnectionProfileId,
    color: &str,
) -> Result<(), PersistenceError> {
    let valid_profile = !profile_id.as_str().is_empty()
        && profile_id.as_str().len() <= 128
        && !profile_id.as_str().contains('\0');
    if valid_profile && is_valid_color_tag(color) {
        Ok(())
    } else {
        Err(PersistenceError::InvalidColorTag)
    }
}

/// A Rune-only environment label assignment for a connection profile.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct EnvironmentLabelAssignment {
    pub profile_id: ConnectionProfileId,
    pub environment: String,
}

/// Typed repository for display-only, Rune-only per-profile environment labels.
///
/// A label is an explicit user preference stored in its own table keyed by
/// profile ID. It is never written to the shared `UniFFI` `ConnectionProfile`
/// record and never alters the profile's explicit access mode.
pub struct ConnectionEnvironmentRepository<'a> {
    store: &'a mut PersistentStore,
}

impl ConnectionEnvironmentRepository<'_> {
    /// Sets or replaces a profile's environment label.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidEnvironmentLabel`] for an invalid
    /// profile ID or a value outside [`ENVIRONMENT_LABELS`], or a redacted
    /// write error.
    pub fn set(
        &mut self,
        profile_id: &ConnectionProfileId,
        environment: &str,
    ) -> Result<(), PersistenceError> {
        validate_environment_label(profile_id, environment)?;
        self.store
            .connection
            .execute(
                "INSERT INTO connection_environments(profile_id, environment) VALUES (?1, ?2)
                 ON CONFLICT(profile_id) DO UPDATE SET environment = excluded.environment",
                (profile_id.as_str(), environment),
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
    }

    /// Reads a profile's environment label, if one has been set.
    ///
    /// # Errors
    /// Returns [`PersistenceError::InvalidEnvironmentLabel`] for an invalid
    /// profile ID or a redacted query error.
    pub fn get(
        &self,
        profile_id: &ConnectionProfileId,
    ) -> Result<Option<String>, PersistenceError> {
        validate_environment_label(profile_id, "dev")?;
        let mut statement = self
            .store
            .connection
            .prepare_cached("SELECT environment FROM connection_environments WHERE profile_id = ?1")
            .map_err(PersistenceError::OperationFailed)?;
        let mut rows = statement
            .query([profile_id.as_str()])
            .map_err(PersistenceError::OperationFailed)?;
        rows.next()
            .map_err(PersistenceError::OperationFailed)?
            .map(|row| {
                row.get::<_, String>(0)
                    .map_err(PersistenceError::OperationFailed)
            })
            .transpose()
    }

    /// Clears a profile's label (the `unset` state) and reports whether it existed.
    ///
    /// # Errors
    /// Returns a redacted error on invalid input or a failed deletion.
    pub fn remove(&mut self, profile_id: &ConnectionProfileId) -> Result<bool, PersistenceError> {
        validate_environment_label(profile_id, "dev")?;
        self.store
            .connection
            .execute(
                "DELETE FROM connection_environments WHERE profile_id = ?1",
                [profile_id.as_str()],
            )
            .map(|changed| changed != 0)
            .map_err(PersistenceError::OperationFailed)
    }

    /// Lists every assigned label in one bounded read for the connection sidebar.
    ///
    /// # Errors
    /// Returns a redacted error when the query cannot be completed.
    pub fn list_all(&self) -> Result<Vec<EnvironmentLabelAssignment>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare_cached(
                "SELECT profile_id, environment FROM connection_environments ORDER BY profile_id ASC",
            )
            .map_err(PersistenceError::OperationFailed)?;
        let assignments = statement
            .query_map([], |row| {
                Ok(EnvironmentLabelAssignment {
                    profile_id: ConnectionProfileId::new(row.get::<_, String>(0)?),
                    environment: row.get(1)?,
                })
            })
            .map_err(PersistenceError::OperationFailed)?
            .collect::<Result<_, _>>()
            .map_err(PersistenceError::OperationFailed)?;
        Ok(assignments)
    }
}

/// Returns whether `environment` is one of the approved display-only labels.
#[must_use]
pub fn is_valid_environment_label(environment: &str) -> bool {
    ENVIRONMENT_LABELS.contains(&environment)
}

fn validate_environment_label(
    profile_id: &ConnectionProfileId,
    environment: &str,
) -> Result<(), PersistenceError> {
    let valid_profile = !profile_id.as_str().is_empty()
        && profile_id.as_str().len() <= 128
        && !profile_id.as_str().contains('\0');
    if valid_profile && is_valid_environment_label(environment) {
        Ok(())
    } else {
        Err(PersistenceError::InvalidEnvironmentLabel)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn empty_store_migrates_and_current_store_is_idempotent() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        store.migrate(APP_MIGRATIONS)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        Ok(())
    }

    #[test]
    fn invalid_and_newer_schema_versions_are_rejected() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        assert!(matches!(
            store.migrate(&[Migration {
                version: 2,
                name: "gap",
                sql: "SELECT 1;"
            }]),
            Err(PersistenceError::InvalidMigrationPlan)
        ));
        let unsupported_version = CURRENT_SCHEMA_VERSION + 1;
        store
            .connection()
            .pragma_update(None, "user_version", unsupported_version)?;
        assert!(matches!(
            store.migrate(APP_MIGRATIONS),
            Err(PersistenceError::UnsupportedSchema {
                found,
                supported
            }) if found == unsupported_version && supported == CURRENT_SCHEMA_VERSION
        ));
        Ok(())
    }

    #[test]
    fn failed_pending_migration_rolls_back_schema_and_version() -> Result<(), PersistenceError> {
        let connection = Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        let mut store = PersistentStore { connection };
        let migrations = [
            Migration {
                version: 1,
                name: "valid",
                sql: "CREATE TABLE first_table(id INTEGER);",
            },
            Migration {
                version: 2,
                name: "broken",
                sql: "CREATE TABLE broken(",
            },
        ];
        assert!(store.migrate(&migrations).is_err());
        assert_eq!(store.schema_version()?, 0);
        let count: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'first_table'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
        Ok(())
    }

    fn settings_contract(store: &mut PersistentStore) -> Result<(), PersistenceError> {
        let key = SettingKey::new("ui.theme'\";");
        let original = SettingValue::new("dark & light");
        let updated = SettingValue::new("system");
        let mut repository = store.settings();
        assert_eq!(repository.read(&key)?, None);
        repository.write(&key, &original)?;
        assert_eq!(repository.read(&key)?, Some(original));
        repository.write(&key, &updated)?;
        assert_eq!(repository.read(&key)?, Some(updated));
        assert!(repository.remove(&key)?);
        assert!(!repository.remove(&key)?);
        Ok(())
    }

    #[test]
    fn repository_contract_runs_in_memory_and_file_backed() -> Result<(), PersistenceError> {
        settings_contract(&mut PersistentStore::open_in_memory()?)?;

        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        {
            let mut store = PersistentStore::open_file(&path)?;
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&path)
                    .expect("state metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let key = SettingKey::new("persistent.setting");
            store
                .settings()
                .write(&key, &SettingValue::new("retained"))?;
        }
        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(
            reopened
                .settings()
                .read(&SettingKey::new("persistent.setting"))?,
            Some(SettingValue::new("retained"))
        );
        settings_contract(&mut reopened)?;
        Ok(())
    }

    #[test]
    fn file_store_uses_wal_journaling_with_normal_synchronization() -> Result<(), PersistenceError>
    {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let store = PersistentStore::open_file(&path)?;
        let journal_mode: String =
            store
                .connection()
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        assert_eq!(journal_mode, "wal");
        let synchronous: i64 = store
            .connection()
            .query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        assert_eq!(synchronous, 1);
        Ok(())
    }

    #[test]
    fn file_store_applies_performance_pragmas() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let store = PersistentStore::open_file(&directory.path().join("state.sqlite"))?;
        let temp_store: i64 = store
            .connection()
            .query_row("PRAGMA temp_store", [], |row| row.get(0))?;
        assert_eq!(temp_store, 2, "temp_store must be MEMORY");
        let cache_size: i64 = store
            .connection()
            .query_row("PRAGMA cache_size", [], |row| row.get(0))?;
        assert_eq!(cache_size, -8192);
        let busy_timeout: i64 = store
            .connection()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        assert_eq!(busy_timeout, 5000);
        Ok(())
    }

    #[test]
    fn reopening_an_up_to_date_store_keeps_schema_and_data() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let version = {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .settings()
                .write(&SettingKey::new("k"), &SettingValue::new("v"))?;
            store.schema_version()?
        };
        let mut reopened = PersistentStore::open_file(&path)?;
        reopened.migrate(APP_MIGRATIONS)?;
        assert_eq!(reopened.schema_version()?, version);
        assert_eq!(
            reopened.settings().read(&SettingKey::new("k"))?,
            Some(SettingValue::new("v"))
        );
        Ok(())
    }

    #[test]
    fn wal_store_recovers_written_data_across_reopen() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store.settings().write(
                &SettingKey::new("wal.recovery"),
                &SettingValue::new("retained"),
            )?;
        }
        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(
            reopened.settings().read(&SettingKey::new("wal.recovery"))?,
            Some(SettingValue::new("retained"))
        );
        let journal_mode: String =
            reopened
                .connection()
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        assert_eq!(journal_mode, "wal", "WAL mode must persist across reopen");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn wal_sidecar_files_are_owner_only() -> Result<(), PersistenceError> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let mut store = PersistentStore::open_file(&path)?;
        store
            .settings()
            .write(&SettingKey::new("sidecar.check"), &SettingValue::new("1"))?;
        for suffix in ["-wal", "-shm"] {
            let sidecar_path = directory.path().join(format!("state.sqlite{suffix}"));
            let metadata = fs::metadata(&sidecar_path)
                .unwrap_or_else(|_| panic!("{suffix} sidecar should exist while open"));
            assert_eq!(
                metadata.permissions().mode() & 0o777,
                0o600,
                "{suffix} sidecar must be owner-only"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn state_file_is_owner_only_from_creation_and_repaired_on_open() -> Result<(), PersistenceError>
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;

        let created = directory.path().join("created.sqlite");
        let store = PersistentStore::open_file(&created)?;
        assert_eq!(
            fs::metadata(&created)
                .map_err(|_| PersistenceError::PermissionFailed)?
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "state file must be owner-only from creation, not after a chmod window"
        );
        drop(store);

        let loose = directory.path().join("loose.sqlite");
        let mut options = fs::OpenOptions::new();
        options.mode(0o644).create(true).write(true);
        options
            .open(&loose)
            .map_err(|_| PersistenceError::PermissionFailed)?;
        assert_eq!(
            fs::metadata(&loose)
                .map_err(|_| PersistenceError::PermissionFailed)?
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        let _store = PersistentStore::open_file(&loose)?;
        assert_eq!(
            fs::metadata(&loose)
                .map_err(|_| PersistenceError::PermissionFailed)?
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "a pre-existing loose mode must still be repaired on open"
        );
        Ok(())
    }

    #[test]
    fn bundled_sqlite_version_meets_the_wal_reset_floor() -> Result<(), PersistenceError> {
        let store = PersistentStore::open_in_memory()?;
        let version: String =
            store
                .connection()
                .query_row("SELECT sqlite_version()", [], |row| row.get(0))?;
        let mut parts = version.split('.');
        let major: u32 = parts
            .next()
            .and_then(|part| part.parse().ok())
            .expect("sqlite major version");
        let minor: u32 = parts
            .next()
            .and_then(|part| part.parse().ok())
            .expect("sqlite minor version");
        let patch: u32 = parts
            .next()
            .and_then(|part| part.parse().ok())
            .expect("sqlite patch version");
        assert!(
            (major, minor, patch) >= MIN_SQLITE_VERSION,
            "bundled SQLite {version} regressed below the {MIN_SQLITE_VERSION:?} floor"
        );
        Ok(())
    }

    #[test]
    fn corrupt_file_returns_redacted_stable_error() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("state.sqlite");
        fs::write(&path, b"not a sqlite database").expect("write corrupt fixture");
        let Err(error) = PersistentStore::open_file(&path) else {
            panic!("corrupt store should fail");
        };
        assert_eq!(error.to_string(), "persistent state operation failed");
        assert!(!error.to_string().contains("state.sqlite"));
    }

    #[test]
    fn schema_contains_expected_state_tables() -> Result<(), PersistenceError> {
        let store = PersistentStore::open_in_memory()?;
        let names: Vec<String> = store
            .connection()
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(
            names,
            [
                "app_settings",
                "connection_color_tags",
                "connection_environments",
                "connection_profiles",
                "credentials",
                "database_catalog_cache",
                "pinned_tables",
                "recent_databases",
                "recent_quick_connects",
                "recent_visited_tables",
                "saved_snippets",
                "sqlite_sequence",
                "table_browse_preferences",
                "table_catalog_cache",
                "table_schema_cache",
                "usage_events"
            ]
        );
        Ok(())
    }

    #[test]
    fn version_one_store_migrates_to_current_schema() -> Result<(), PersistenceError> {
        let connection = Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        connection.execute_batch(APP_MIGRATIONS[0].sql)?;
        connection.pragma_update(None, "user_version", 1)?;
        let mut store = PersistentStore { connection };

        store.migrate(APP_MIGRATIONS)?;

        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        let count: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'credentials'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        let profiles: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'connection_profiles'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(profiles, 1);
        Ok(())
    }

    #[test]
    fn version_three_profile_migrates_without_environment() -> Result<(), PersistenceError> {
        let connection = Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        for migration in &APP_MIGRATIONS[..3] {
            connection.execute_batch(migration.sql)?;
        }
        connection.execute(
            "INSERT INTO connection_profiles(
                profile_id, name, host, port, username, environment, access_mode, tls_mode, default_database
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            (
                "legacy-profile",
                "Legacy",
                "legacy.example.test",
                3306,
                "reader",
                "production",
                "read_only",
                "required",
                "tenant_a",
            ),
        )?;
        connection.execute(
            "INSERT INTO credentials(credential_id, profile_id, cleartext_password)
             VALUES (?1, ?2, ?3)",
            (
                "credential:legacy-profile",
                "legacy-profile",
                "fixture-password",
            ),
        )?;
        connection.pragma_update(None, "user_version", 3)?;
        let mut store = PersistentStore { connection };

        store.migrate(APP_MIGRATIONS)?;

        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        let profile = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("legacy-profile"))?
            .expect("legacy profile should survive");
        assert_eq!(profile.name(), "Legacy");
        assert_eq!(profile.access_mode(), AccessMode::ReadOnly);
        assert_eq!(profile.default_database(), Some("tenant_a"));
        assert!(store
            .credentials()
            .read(&CredentialProfileId::new("legacy-profile"))?
            .is_some());
        let columns: Vec<String> = store
            .connection()
            .prepare("PRAGMA table_info(connection_profiles)")?
            .query_map([], |row| row.get(1))?
            .collect::<Result<_, _>>()?;
        assert!(!columns.iter().any(|column| column == "environment"));
        Ok(())
    }

    fn stored(id: &str, profile_id: &str, password: &str) -> StoredCredential {
        StoredCredential::new(
            CredentialId::new(id),
            CredentialProfileId::new(profile_id),
            CleartextCredential::new(password),
        )
    }

    #[test]
    fn credentials_create_replace_read_update_delete_and_preserve_identity(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile_id = CredentialProfileId::new("profile-a");
        let original = stored("credential-a", "profile-a", "first-test-password");
        let replacement = stored("different-id", "profile-a", "second-test-password");

        assert_eq!(store.credentials().read(&profile_id)?, None);
        assert_eq!(store.credentials().create_or_replace(&original)?, original);

        let retained_identity = store.credentials().create_or_replace(&replacement)?;
        assert_eq!(retained_identity.id(), original.id());
        assert_eq!(
            retained_identity.credential().expose(),
            "second-test-password"
        );

        let updated = stored("credential-a", "profile-b", "updated-test-password");
        assert!(store.credentials().update(&updated)?);
        assert_eq!(store.credentials().read(&profile_id)?, None);
        assert_eq!(
            store
                .credentials()
                .read(&CredentialProfileId::new("profile-b"))?,
            Some(updated)
        );
        assert!(!store.credentials().update(&stored(
            "missing-credential",
            "profile-c",
            "irrelevant-test-password"
        ))?);
        assert!(store
            .credentials()
            .delete(&CredentialProfileId::new("profile-b"))?);
        assert!(!store
            .credentials()
            .delete(&CredentialProfileId::new("profile-b"))?);
        Ok(())
    }

    #[test]
    fn credentials_persist_after_file_reopen() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile_id = CredentialProfileId::new("profile-persisted");
        let credential = stored(
            "credential-persisted",
            profile_id.as_str(),
            "persisted-test-password",
        );
        PersistentStore::open_file(&path)?
            .credentials()
            .create_or_replace(&credential)?;

        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(reopened.credentials().read(&profile_id)?, Some(credential));
        Ok(())
    }

    #[test]
    fn credential_sql_uses_expected_schema_and_parameterized_queries(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let unsafe_profile = CredentialProfileId::new("profile' OR 1=1 --");
        let unsafe_password = "password' OR 1=1 --";
        let credential = stored(
            "credential-quoted",
            unsafe_profile.as_str(),
            unsafe_password,
        );

        store.credentials().create_or_replace(&credential)?;
        assert_eq!(store.credentials().read(&unsafe_profile)?, Some(credential));
        let columns: Vec<String> = store
            .connection()
            .prepare("PRAGMA table_info(credentials)")?
            .query_map([], |row| row.get(1))?
            .collect::<Result<_, _>>()?;
        assert_eq!(
            columns,
            ["credential_id", "profile_id", "cleartext_password"]
        );
        Ok(())
    }

    #[test]
    fn credential_diagnostics_and_errors_redact_passwords() -> Result<(), PersistenceError> {
        let password = "credential-password-must-not-appear";
        let credential = stored("credential-redacted", "profile-redacted", password);
        assert!(!format!("{credential:?}").contains(password));
        assert!(!format!("{:?}", credential.credential()).contains(password));

        let mut store = PersistentStore::open_in_memory()?;
        store.credentials().create_or_replace(&credential)?;
        store.connection.execute_batch("DROP TABLE credentials;")?;
        let error = store
            .credentials()
            .read(&CredentialProfileId::new("profile-redacted"))
            .expect_err("query should fail after dropping the table");
        assert!(!error.to_string().contains(password));
        assert!(!format!("{error:?}").contains(password));
        Ok(())
    }

    #[test]
    fn profile_and_credential_are_saved_deleted_and_reopened_atomically(
    ) -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("profile-a"),
            "Demo",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadOnly,
            TlsMode::Required,
            Some("tenant_a".to_owned()),
        );
        let password = CleartextCredential::new("profile-test-password");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store.connection_profiles().save(&profile, &password)?;
            assert_eq!(store.connection_profiles().list()?, vec![profile.clone()]);
            assert_eq!(
                store
                    .credentials()
                    .read(&CredentialProfileId::new("profile-a"))?
                    .expect("credential should exist")
                    .credential()
                    .expose(),
                "profile-test-password"
            );
        }
        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(
            reopened
                .connection_profiles()
                .read(&ConnectionProfileId::new("profile-a"))?,
            Some(profile)
        );
        assert!(reopened
            .connection_profiles()
            .delete(&ConnectionProfileId::new("profile-a"))?);
        assert_eq!(
            reopened
                .credentials()
                .read(&CredentialProfileId::new("profile-a"))?,
            None
        );
        Ok(())
    }

    #[test]
    fn tunnel_profile_persists_with_empty_credentials() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("sdm-tunnel"),
            "SDM tunnel",
            "127.0.0.1",
            3306,
            "",
            AccessMode::ReadOnly,
            TlsMode::Preferred,
            None,
        );
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        let loaded = reopened
            .connection_profiles()
            .read(&ConnectionProfileId::new("sdm-tunnel"))?
            .expect("profile should persist");
        assert!(loaded.username().is_empty());
        assert!(reopened
            .credentials()
            .read(&CredentialProfileId::new("sdm-tunnel"))?
            .expect("empty credential row should persist")
            .credential()
            .expose()
            .is_empty());
        Ok(())
    }

    #[test]
    fn profile_folder_round_trips_and_is_optional() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let grouped = ConnectionProfile::new_with_folder(
            ConnectionProfileId::new("grouped"),
            "Grouped",
            "127.0.0.1",
            3306,
            "",
            AccessMode::ReadOnly,
            TlsMode::Disabled,
            None,
            Some("Stage".to_owned()),
        );
        let ungrouped = ConnectionProfile::new(
            ConnectionProfileId::new("ungrouped"),
            "Ungrouped",
            "127.0.0.1",
            3307,
            "",
            AccessMode::ReadOnly,
            TlsMode::Disabled,
            None,
        );
        store
            .connection_profiles()
            .save(&grouped, &CleartextCredential::new(""))?;
        store
            .connection_profiles()
            .save(&ungrouped, &CleartextCredential::new(""))?;
        assert_eq!(
            store.connection_profiles().read(grouped.id())?,
            Some(grouped)
        );
        assert_eq!(
            store.connection_profiles().read(ungrouped.id())?,
            Some(ungrouped)
        );
        Ok(())
    }

    #[test]
    fn folder_move_updates_only_the_folder_and_keeps_the_credential() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("moving"),
            "Moving",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadWrite,
            TlsMode::Required,
            Some("tenant".to_owned()),
        );
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new("kept-password"))?;

        assert!(store
            .connection_profiles()
            .set_folder(profile.id(), Some("Staging"))?);
        let moved = store
            .connection_profiles()
            .read(profile.id())?
            .expect("profile still exists");
        assert_eq!(moved.folder(), Some("Staging"));
        assert_eq!(moved.access_mode(), profile.access_mode());
        assert_eq!(moved.host(), profile.host());
        assert_eq!(moved.port(), profile.port());
        assert_eq!(moved.default_database(), profile.default_database());
        assert_eq!(
            store
                .credentials()
                .read(&CredentialProfileId::new("moving"))?
                .expect("credential survives a folder move")
                .credential()
                .expose(),
            "kept-password"
        );

        assert!(store.connection_profiles().set_folder(profile.id(), None)?);
        assert_eq!(
            store
                .connection_profiles()
                .read(profile.id())?
                .expect("profile still exists")
                .folder(),
            None
        );
        assert!(!store
            .connection_profiles()
            .set_folder(&ConnectionProfileId::new("missing"), Some("Staging"))?);
        Ok(())
    }

    fn recent_profile(id: &str) -> ConnectionProfile {
        ConnectionProfile::new(
            ConnectionProfileId::new(id),
            format!("Profile {id}"),
            "127.0.0.1",
            3306,
            "",
            AccessMode::ReadOnly,
            TlsMode::Disabled,
            None,
        )
    }

    #[test]
    fn recent_databases_promote_duplicates_and_cap_per_profile() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let first = recent_profile("profile-a");
        let second = recent_profile("profile-b");
        store
            .connection_profiles()
            .save(&first, &CleartextCredential::new(""))?;
        store
            .connection_profiles()
            .save(&second, &CleartextCredential::new(""))?;

        for database in ["one", "two", "three", "four", "five", "six"] {
            store.recent_databases().record(first.id(), database)?;
        }
        store.recent_databases().record(first.id(), "three")?;
        store.recent_databases().record(second.id(), "other")?;

        assert_eq!(
            store.recent_databases().list(first.id())?,
            ["three", "six", "five", "four", "two"]
        );
        assert_eq!(store.recent_databases().list(second.id())?, ["other"]);
        Ok(())
    }

    #[test]
    fn recent_databases_reopen_and_cascade_with_profile_deletion() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store.recent_databases().record(profile.id(), "tenant_a")?;
            store.recent_databases().record(profile.id(), "tenant_b")?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(
            reopened.recent_databases().list(profile.id())?,
            ["tenant_b", "tenant_a"]
        );
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened.recent_databases().list(profile.id())?.is_empty());
        Ok(())
    }

    #[test]
    fn recent_database_rejects_invalid_names_without_leaking_values() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let unsafe_name = " tenant-password-like-value ";
        let error = store
            .recent_databases()
            .record(profile.id(), unsafe_name)
            .expect_err("whitespace-padded database names must fail");
        assert_eq!(error.to_string(), "recent database is invalid");
        assert!(!format!("{error:?}").contains(unsafe_name));
        Ok(())
    }

    #[test]
    fn recent_quick_connects_are_global_promoted_deduplicated_and_capped(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let first = recent_profile("profile-a");
        let second = recent_profile("profile-b");
        store
            .connection_profiles()
            .save(&first, &CleartextCredential::new(""))?;
        store
            .connection_profiles()
            .save(&second, &CleartextCredential::new(""))?;

        for index in 0..11 {
            store.recent_quick_connects().record(
                if index == 10 { second.id() } else { first.id() },
                &format!("database_{index}"),
                "orders",
            )?;
        }
        store
            .recent_quick_connects()
            .record(first.id(), "database_2", "invoices")?;

        let destinations = store.recent_quick_connects().list()?;
        assert_eq!(destinations.len(), MAX_RECENT_QUICK_CONNECTS);
        assert_eq!(destinations[0].profile_id, first.id().clone());
        assert_eq!(destinations[0].database_name, "database_2");
        assert_eq!(destinations[0].table_name, "invoices");
        assert_eq!(
            destinations
                .iter()
                .filter(|destination| destination.database_name == "database_2")
                .count(),
            1
        );
        assert!(destinations
            .iter()
            .all(|destination| destination.table_name == "orders"
                || destination.table_name == "invoices"));
        assert!(destinations
            .iter()
            .any(|destination| destination.profile_id.as_str() == second.id().as_str()));
        assert!(!destinations
            .iter()
            .any(|destination| destination.database_name == "database_0"));
        Ok(())
    }

    #[test]
    fn recent_quick_connects_reopen_and_cascade_with_profile_deletion(
    ) -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store
                .recent_quick_connects()
                .record(profile.id(), "tenant_a", "orders")?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        let destinations = reopened.recent_quick_connects().list()?;
        assert_eq!(destinations.len(), 1);
        assert_eq!(destinations[0].profile_id, profile.id().clone());
        assert_eq!(destinations[0].database_name, "tenant_a");
        assert_eq!(destinations[0].table_name, "orders");
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened.recent_quick_connects().list()?.is_empty());
        Ok(())
    }

    #[test]
    fn recent_quick_connect_rejects_invalid_names_without_leaking_values(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let unsafe_name = " tenant-password-like-value ";
        let error = store
            .recent_quick_connects()
            .record(profile.id(), unsafe_name, "orders")
            .expect_err("whitespace-padded database names must fail");
        assert_eq!(error.to_string(), "recent quick connect is invalid");
        assert!(!format!("{error:?}").contains(unsafe_name));
        assert!(matches!(
            store
                .recent_quick_connects()
                .record(profile.id(), "tenant_a", " invalid "),
            Err(PersistenceError::InvalidRecentQuickConnect)
        ));
        Ok(())
    }

    #[test]
    fn recent_visited_tables_are_global_promoted_deduplicated_and_capped(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let first = recent_profile("profile-a");
        let second = recent_profile("profile-b");
        store
            .connection_profiles()
            .save(&first, &CleartextCredential::new(""))?;
        store
            .connection_profiles()
            .save(&second, &CleartextCredential::new(""))?;

        for index in 0..=MAX_RECENT_VISITED_TABLES {
            store.recent_visited_tables().record(
                if index == MAX_RECENT_VISITED_TABLES {
                    second.id()
                } else {
                    first.id()
                },
                &format!("database_{index}"),
                "orders",
            )?;
        }
        // The same triple recorded twice promotes instead of duplicating.
        store
            .recent_visited_tables()
            .record(first.id(), "database_2", "orders")?;
        // A different table in the same database is a distinct triple.
        store
            .recent_visited_tables()
            .record(first.id(), "database_2", "invoices")?;

        let destinations = store.recent_visited_tables().list()?;
        assert_eq!(destinations.len(), MAX_RECENT_VISITED_TABLES);
        assert_eq!(destinations[0].profile_id, first.id().clone());
        assert_eq!(destinations[0].database_name, "database_2");
        assert_eq!(destinations[0].table_name, "invoices");
        assert_eq!(destinations[1].table_name, "orders");
        assert_eq!(destinations[1].database_name, "database_2");
        assert!(destinations
            .iter()
            .any(|destination| destination.profile_id.as_str() == second.id().as_str()));
        assert!(!destinations
            .iter()
            .any(|destination| destination.database_name == "database_0"));
        Ok(())
    }

    #[test]
    fn recent_visited_tables_reopen_and_cascade_with_profile_deletion(
    ) -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store
                .recent_visited_tables()
                .record(profile.id(), "tenant_a", "orders")?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        let destinations = reopened.recent_visited_tables().list()?;
        assert_eq!(destinations.len(), 1);
        assert_eq!(destinations[0].profile_id, profile.id().clone());
        assert_eq!(destinations[0].database_name, "tenant_a");
        assert_eq!(destinations[0].table_name, "orders");
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened.recent_visited_tables().list()?.is_empty());
        Ok(())
    }

    #[test]
    fn recent_visited_table_rejects_invalid_names_without_leaking_values(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let unsafe_name = " tenant-password-like-value ";
        let error = store
            .recent_visited_tables()
            .record(profile.id(), unsafe_name, "orders")
            .expect_err("whitespace-padded database names must fail");
        assert_eq!(error.to_string(), "recent visited table is invalid");
        assert!(!format!("{error:?}").contains(unsafe_name));
        assert!(matches!(
            store
                .recent_visited_tables()
                .record(profile.id(), "tenant_a", " invalid "),
            Err(PersistenceError::InvalidRecentVisitedTable)
        ));
        assert!(matches!(
            store
                .recent_visited_tables()
                .record(profile.id(), "", "orders"),
            Err(PersistenceError::InvalidRecentVisitedTable)
        ));
        Ok(())
    }

    #[test]
    fn default_page_size_setting_round_trips_and_rejects_non_preset() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        assert_eq!(store.settings().read_default_page_size()?, None);
        store.settings().write_default_page_size(100)?;
        assert_eq!(store.settings().read_default_page_size()?, Some(100));
        store.settings().write_default_page_size(50)?;
        assert_eq!(store.settings().read_default_page_size()?, Some(50));
        assert!(matches!(
            store.settings().write_default_page_size(30),
            Err(PersistenceError::InvalidDefaultPageSize)
        ));
        Ok(())
    }

    #[test]
    fn connect_timeout_setting_round_trips_and_rejects_out_of_range() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        assert_eq!(store.settings().read_connect_timeout_secs()?, None);
        store.settings().write_connect_timeout_secs(30)?;
        assert_eq!(store.settings().read_connect_timeout_secs()?, Some(30));
        store.settings().write_connect_timeout_secs(1)?;
        assert_eq!(store.settings().read_connect_timeout_secs()?, Some(1));
        store.settings().write_connect_timeout_secs(600)?;
        assert_eq!(store.settings().read_connect_timeout_secs()?, Some(600));
        assert!(matches!(
            store.settings().write_connect_timeout_secs(0),
            Err(PersistenceError::InvalidConnectTimeout)
        ));
        assert!(matches!(
            store.settings().write_connect_timeout_secs(601),
            Err(PersistenceError::InvalidConnectTimeout)
        ));
        Ok(())
    }

    #[test]
    fn query_timeout_setting_round_trips_and_rejects_out_of_range() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        assert_eq!(store.settings().read_query_timeout_secs()?, None);
        store.settings().write_query_timeout_secs(90)?;
        assert_eq!(store.settings().read_query_timeout_secs()?, Some(90));
        store.settings().write_query_timeout_secs(1)?;
        assert_eq!(store.settings().read_query_timeout_secs()?, Some(1));
        store.settings().write_query_timeout_secs(600)?;
        assert_eq!(store.settings().read_query_timeout_secs()?, Some(600));
        assert!(matches!(
            store.settings().write_query_timeout_secs(0),
            Err(PersistenceError::InvalidQueryTimeout)
        ));
        assert!(matches!(
            store.settings().write_query_timeout_secs(601),
            Err(PersistenceError::InvalidQueryTimeout)
        ));
        Ok(())
    }

    #[test]
    fn connect_and_query_timeout_defaults_preserve_previous_hardcoded_values() {
        assert_eq!(DEFAULT_CONNECT_TIMEOUT_SECS, 10);
        assert_eq!(DEFAULT_QUERY_TIMEOUT_SECS, 60);
    }

    #[test]
    fn default_sort_setting_round_trips() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        assert_eq!(store.settings().read_default_sort()?, None);
        let sort = TableSort {
            column: "created_at".to_owned(),
            direction: SortDirection::Descending,
        };
        store.settings().write_default_sort(&sort)?;
        assert_eq!(store.settings().read_default_sort()?, Some(sort));
        Ok(())
    }

    fn browse_filter(column: &str, operator: FilterOperator, value: Option<&str>) -> TableFilter {
        TableFilter {
            column: column.to_owned(),
            operator,
            value: value.map(str::to_owned),
            second_value: None,
        }
    }

    #[test]
    fn table_browse_preference_round_trips_filters_and_sort() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        assert_eq!(
            store
                .table_browse_preferences()
                .load(profile.id(), "tenant_a", "orders")?,
            None
        );

        let filters = vec![
            browse_filter("status", FilterOperator::Equal, Some("shipped")),
            browse_filter("notes", FilterOperator::IsNull, None),
        ];
        let sort = TableSort {
            column: "created_at".to_owned(),
            direction: SortDirection::Ascending,
        };
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &filters,
            Some(&sort),
        )?;

        let loaded = store
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .expect("preference should be saved");
        assert_eq!(loaded.filters(), filters.as_slice());
        assert_eq!(loaded.sort(), Some(&sort));
        Ok(())
    }

    #[test]
    fn table_browse_preference_empty_filters_and_no_sort_round_trip() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .table_browse_preferences()
            .save(profile.id(), "tenant_a", "orders", &[], None)?;
        let loaded = store
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .expect("preference should be saved");
        assert!(loaded.filters().is_empty());
        assert_eq!(loaded.sort(), None);
        Ok(())
    }

    #[test]
    fn table_browse_preference_save_replaces_rather_than_appends() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        let first_filters = vec![browse_filter("status", FilterOperator::Equal, Some("open"))];
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &first_filters,
            None,
        )?;

        let second_filters = vec![
            browse_filter("region", FilterOperator::Contains, Some("us")),
            browse_filter("amount", FilterOperator::GreaterThan, Some("100")),
        ];
        let second_sort = TableSort {
            column: "amount".to_owned(),
            direction: SortDirection::Descending,
        };
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &second_filters,
            Some(&second_sort),
        )?;

        let loaded = store
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .expect("preference should be saved");
        assert_eq!(loaded.filters(), second_filters.as_slice());
        assert_eq!(loaded.sort(), Some(&second_sort));

        let count: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM table_browse_preferences",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn table_browse_preference_cascades_with_profile_deletion() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store.table_browse_preferences().save(
                profile.id(),
                "tenant_a",
                "orders",
                &[browse_filter("status", FilterOperator::Equal, Some("open"))],
                None,
            )?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        assert!(reopened
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .is_some());
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .is_none());
        Ok(())
    }

    #[test]
    fn table_browse_preference_filters_round_trip_special_characters(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        let filters = vec![
            browse_filter(
                "na\"me\\line\n",
                FilterOperator::Contains,
                Some("value with \"quotes\", a backslash \\, a tab\t, and emoji 🎉"),
            ),
            browse_filter("empty", FilterOperator::NotEqual, Some("")),
        ];
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &filters,
            None,
        )?;

        let loaded = store
            .table_browse_preferences()
            .load(profile.id(), "tenant_a", "orders")?
            .expect("preference should be saved");
        assert_eq!(loaded.filters(), filters.as_slice());
        assert_eq!(loaded.sort(), None);
        Ok(())
    }

    #[test]
    fn table_browse_preference_rejects_invalid_table_name() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let error = store
            .table_browse_preferences()
            .save(profile.id(), "tenant_a", "  padded  ", &[], None)
            .expect_err("whitespace-padded table names must fail");
        assert_eq!(error.to_string(), "table browse preference is invalid");
        Ok(())
    }

    fn cached_column(
        name: &str,
        data_type: &str,
        nullable: bool,
        column_key: &str,
        is_auto_increment: bool,
    ) -> CachedColumn {
        CachedColumn {
            name: name.to_owned(),
            data_type: data_type.to_owned(),
            nullable,
            column_key: column_key.to_owned(),
            is_auto_increment,
        }
    }

    fn columns_only_schema(columns: &[CachedColumn]) -> CachedTableSchema {
        CachedTableSchema {
            columns: columns.to_vec(),
            stats: None,
            indexes: Vec::new(),
        }
    }

    fn fixture_table_stats() -> CachedTableStats {
        CachedTableStats {
            engine: Some("InnoDB".to_owned()),
            collation: Some("utf8mb4_0900_ai_ci".to_owned()),
            comment: None,
            estimated_rows: Some(6),
            data_length: Some(16_384),
            index_length: Some(32_768),
            created_at: Some("2026-08-23 10:00:00".to_owned()),
            updated_at: None,
            data_free: Some(0),
            avg_row_length: Some(128),
            row_format: Some("Dynamic".to_owned()),
            auto_increment_next: Some(7),
            charset: Some("utf8mb4".to_owned()),
        }
    }

    fn fixture_table_indexes() -> Vec<CachedTableIndex> {
        vec![
            CachedTableIndex {
                name: "PRIMARY".to_owned(),
                columns: ["id".to_owned()].to_vec(),
                is_unique: true,
                is_primary: true,
                index_type: "BTREE".to_owned(),
                cardinality: Some(6),
            },
            CachedTableIndex {
                name: "idx_orders_grp".to_owned(),
                columns: ["grp".to_owned(), "email".to_owned()].to_vec(),
                is_unique: false,
                is_primary: false,
                index_type: "BTREE".to_owned(),
                cardinality: None,
            },
        ]
    }

    #[test]
    fn table_schema_cache_round_trips_columns() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            None
        );

        let columns = vec![
            cached_column("id", "bigint", false, "PRI", true),
            cached_column("status", "varchar(32)", true, "", false),
        ];
        store.table_schema_cache().write(
            profile.id(),
            "tenant_a",
            "orders",
            &columns_only_schema(&columns),
        )?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            Some(columns_only_schema(&columns))
        );
        Ok(())
    }

    #[test]
    fn table_schema_cache_round_trips_stats_and_indexes_with_null_fields(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        let schema = CachedTableSchema {
            columns: vec![cached_column("id", "bigint", false, "PRI", true)],
            stats: Some(fixture_table_stats()),
            indexes: fixture_table_indexes(),
        };
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_a", "orders", &schema)?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            Some(schema),
            "stats and indexes must survive the durable round trip"
        );

        let sparse = CachedTableSchema {
            columns: vec![cached_column("id", "bigint", false, "PRI", true)],
            stats: Some(CachedTableStats {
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
            }),
            indexes: Vec::new(),
        };
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_a", "orders", &sparse)?;
        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            Some(sparse)
        );
        Ok(())
    }

    #[test]
    fn table_schema_cache_rejects_corrupt_stats_and_indexes_json() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store.table_schema_cache().write(
            profile.id(),
            "tenant_a",
            "orders",
            &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
        )?;

        store
            .with_transaction(|transaction| {
                transaction.execute(
                    "UPDATE table_schema_cache SET stats_json = '{\"engine\":' WHERE profile_id = ?1",
                    [profile.id().as_str()],
                )?;
                Ok(())
            })
            .expect("corruption update applies");
        assert!(
            matches!(
                store
                    .table_schema_cache()
                    .read(profile.id(), "tenant_a", "orders"),
                Err(PersistenceError::InvalidTableSchemaCache)
            ),
            "malformed stats JSON must surface as a redacted invalid-entry error"
        );

        store
            .with_transaction(|transaction| {
                transaction.execute(
                    "UPDATE table_schema_cache \
                     SET stats_json = NULL, indexes_json = '[{\"name\":' \
                     WHERE profile_id = ?1",
                    [profile.id().as_str()],
                )?;
                Ok(())
            })
            .expect("second corruption update applies");
        assert!(matches!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::InvalidTableSchemaCache)
        ));
        Ok(())
    }

    #[test]
    fn table_schema_cache_write_replaces_rather_than_appends() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        store.table_schema_cache().write(
            profile.id(),
            "tenant_a",
            "orders",
            &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
        )?;
        let second = CachedTableSchema {
            columns: vec![
                cached_column("id", "bigint", false, "PRI", true),
                cached_column("amount", "decimal(10,2)", true, "", false),
            ],
            stats: Some(fixture_table_stats()),
            indexes: fixture_table_indexes(),
        };
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_a", "orders", &second)?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            Some(second)
        );
        let count: u32 =
            store
                .connection()
                .query_row("SELECT COUNT(*) FROM table_schema_cache", [], |row| {
                    row.get(0)
                })?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn table_schema_cache_invalidate_clears_single_entry() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let full_row = CachedTableSchema {
            columns: vec![cached_column("id", "bigint", false, "PRI", true)],
            stats: Some(fixture_table_stats()),
            indexes: fixture_table_indexes(),
        };
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_a", "orders", &full_row)?;

        assert!(store
            .table_schema_cache()
            .read(profile.id(), "tenant_a", "orders")?
            .is_some_and(|cached| cached.stats.is_some() && !cached.indexes.is_empty()));

        assert!(store
            .table_schema_cache()
            .invalidate(profile.id(), "tenant_a", "orders")?);
        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            None,
            "invalidation must clear columns, stats, and indexes together"
        );
        assert!(!store
            .table_schema_cache()
            .invalidate(profile.id(), "tenant_a", "orders")?);
        Ok(())
    }

    #[test]
    fn table_schema_cache_invalidate_profile_clears_every_table() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let full_row = CachedTableSchema {
            columns: vec![cached_column("id", "bigint", false, "PRI", true)],
            stats: Some(fixture_table_stats()),
            indexes: fixture_table_indexes(),
        };
        for table in ["orders", "customers"] {
            store
                .table_schema_cache()
                .write(profile.id(), "tenant_a", table, &full_row)?;
        }

        store
            .table_schema_cache()
            .invalidate_profile(profile.id())?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            None
        );
        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "customers")?,
            None
        );
        Ok(())
    }

    #[test]
    fn table_schema_cache_cascades_with_profile_deletion() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store.table_schema_cache().write(
                profile.id(),
                "tenant_a",
                "orders",
                &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
            )?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        assert!(reopened
            .table_schema_cache()
            .read(profile.id(), "tenant_a", "orders")?
            .is_some());
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened
            .table_schema_cache()
            .read(profile.id(), "tenant_a", "orders")?
            .is_none());
        Ok(())
    }

    #[test]
    fn table_schema_cache_rejects_invalid_table_name() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let error = store
            .table_schema_cache()
            .write(
                profile.id(),
                "tenant_a",
                "  padded  ",
                &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
            )
            .expect_err("whitespace-padded table names must fail");
        assert_eq!(error.to_string(), "table schema cache entry is invalid");
        Ok(())
    }

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn database_catalog_cache_round_trips_databases() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        assert_eq!(store.database_catalog_cache().read(profile.id())?, None);

        let databases = names(&["tenant_a", "tenant_b"]);
        store
            .database_catalog_cache()
            .write(profile.id(), &databases, false)?;

        assert_eq!(
            store.database_catalog_cache().read(profile.id())?,
            Some(CachedDatabaseCatalog {
                databases,
                has_more: false
            })
        );
        Ok(())
    }

    #[test]
    fn database_catalog_cache_write_replaces_rather_than_appends() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        store
            .database_catalog_cache()
            .write(profile.id(), &names(&["tenant_a"]), false)?;
        let second = names(&["tenant_a", "tenant_b", "tenant_c"]);
        store
            .database_catalog_cache()
            .write(profile.id(), &second, true)?;

        assert_eq!(
            store.database_catalog_cache().read(profile.id())?,
            Some(CachedDatabaseCatalog {
                databases: second,
                has_more: true
            })
        );
        let count: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM database_catalog_cache",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn database_catalog_cache_invalidate_clears_entry() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .database_catalog_cache()
            .write(profile.id(), &names(&["tenant_a"]), false)?;

        assert!(store.database_catalog_cache().invalidate(profile.id())?);
        assert_eq!(store.database_catalog_cache().read(profile.id())?, None);
        assert!(!store.database_catalog_cache().invalidate(profile.id())?);
        Ok(())
    }

    #[test]
    fn database_catalog_cache_invalidate_profile_clears_entry() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .database_catalog_cache()
            .write(profile.id(), &names(&["tenant_a"]), false)?;

        store
            .database_catalog_cache()
            .invalidate_profile(profile.id())?;

        assert_eq!(store.database_catalog_cache().read(profile.id())?, None);
        Ok(())
    }

    #[test]
    fn database_catalog_cache_cascades_with_profile_deletion() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store
                .database_catalog_cache()
                .write(profile.id(), &names(&["tenant_a"]), false)?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        assert!(reopened
            .database_catalog_cache()
            .read(profile.id())?
            .is_some());
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened
            .database_catalog_cache()
            .read(profile.id())?
            .is_none());
        Ok(())
    }

    #[test]
    fn table_catalog_cache_round_trips_tables() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            None
        );

        let tables = names(&["orders", "customers"]);
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &tables, false)?;

        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            Some(CachedTableCatalog {
                tables,
                has_more: false
            })
        );
        Ok(())
    }

    #[test]
    fn table_catalog_cache_write_replaces_rather_than_appends() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &names(&["orders"]), false)?;
        let second = names(&["orders", "customers"]);
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &second, true)?;

        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            Some(CachedTableCatalog {
                tables: second,
                has_more: true
            })
        );
        let count: u32 = store.connection().query_row(
            "SELECT COUNT(*) FROM table_catalog_cache",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        Ok(())
    }

    #[test]
    fn table_catalog_cache_invalidate_clears_single_entry() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &names(&["orders"]), false)?;

        assert!(store
            .table_catalog_cache()
            .invalidate(profile.id(), "tenant_a")?);
        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            None
        );
        assert!(!store
            .table_catalog_cache()
            .invalidate(profile.id(), "tenant_a")?);
        Ok(())
    }

    #[test]
    fn table_catalog_cache_invalidate_profile_clears_every_database() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &names(&["orders"]), false)?;
        store.table_catalog_cache().write(
            profile.id(),
            "tenant_b",
            &names(&["invoices"]),
            false,
        )?;

        store
            .table_catalog_cache()
            .invalidate_profile(profile.id())?;

        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            None
        );
        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_b")?,
            None
        );
        Ok(())
    }

    #[test]
    fn table_catalog_cache_cascades_with_profile_deletion() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let profile = recent_profile("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            store.table_catalog_cache().write(
                profile.id(),
                "tenant_a",
                &names(&["orders"]),
                false,
            )?;
        }

        let mut reopened = PersistentStore::open_file(&path)?;
        assert!(reopened
            .table_catalog_cache()
            .read(profile.id(), "tenant_a")?
            .is_some());
        assert!(reopened.connection_profiles().delete(profile.id())?);
        assert!(reopened
            .table_catalog_cache()
            .read(profile.id(), "tenant_a")?
            .is_none());
        Ok(())
    }

    #[test]
    fn table_catalog_cache_rejects_invalid_database_name() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let error = store
            .table_catalog_cache()
            .write(profile.id(), "  padded  ", &names(&["orders"]), false)
            .expect_err("whitespace-padded database names must fail");
        assert_eq!(error.to_string(), "table catalog cache entry is invalid");
        Ok(())
    }

    #[test]
    fn table_filters_codec_round_trips_operators_nulls_and_escapes() {
        let filters = vec![
            browse_filter("status", FilterOperator::Equal, Some("shipped")),
            browse_filter("status", FilterOperator::In, Some("(shipped, pending)")),
            browse_filter("status", FilterOperator::NotIn, Some("cancelled")),
            browse_filter("note", FilterOperator::NotEqual, Some("")),
            browse_filter("region", FilterOperator::Contains, Some("us")),
            browse_filter("amount", FilterOperator::GreaterThan, Some("100")),
            browse_filter("amount", FilterOperator::GreaterOrEqual, Some("100")),
            browse_filter("amount", FilterOperator::LessThan, Some("100")),
            browse_filter("amount", FilterOperator::LessOrEqual, Some("100")),
            TableFilter {
                column: "amount".to_owned(),
                operator: FilterOperator::Between,
                value: Some("100".to_owned()),
                second_value: Some("200".to_owned()),
            },
            TableFilter {
                column: "amount".to_owned(),
                operator: FilterOperator::NotBetween,
                value: Some("100".to_owned()),
                second_value: Some("200".to_owned()),
            },
            browse_filter("deleted_at", FilterOperator::IsNull, None),
            browse_filter("updated_at", FilterOperator::IsNotNull, None),
            browse_filter(
                "na\u{1}me",
                FilterOperator::Contains,
                Some("quote \" back \\ slash newline\n cr\r tab\t emoji 🎉 café"),
            ),
        ];
        let decoded =
            parse_table_filters(&encode_table_filters(&filters)).expect("encoded filters re-parse");
        assert_eq!(decoded, filters);

        let encoded =
            encode_table_filters(&[browse_filter("a\u{1}b", FilterOperator::Equal, None)]);
        assert_eq!(
            encoded,
            "[{\"column\":\"a\\u0001b\",\"operator\":\"equal\",\"value\":null,\"second_value\":null}]"
        );

        let old = parse_table_filters(
            "[{\"column\":\"amount\",\"operator\":\"between\",\"value\":\"100\"}]",
        )
        .expect("old filters without a second value remain readable");
        assert_eq!(old[0].second_value, None);
    }

    #[test]
    fn decode_table_filters_rejects_malformed_input() {
        let malformed = [
            "",
            "[",
            "[{]",
            "[{}]",
            "{\"column\":\"a\"}",
            "[{\"column\":\"a\"}]",
            "[{\"column\":\"a\",\"operator\":\"bogus\",\"value\":null}]",
            "[{\"unknown\":1}]",
            "[{\"column\":5,\"operator\":\"equal\",\"value\":null}]",
            "[{\"column\":\"a\",\"operator\":\"equal\",\"value\":5}]",
            "[{\"column\":\"a\",\"operator\":\"equal\",\"value\":null},]",
            "[{\"column\":\"a\",\"operator\":\"equal\",\"value\":null}",
        ];
        for json in malformed {
            assert!(
                matches!(
                    decode_table_filters(json),
                    Err(PersistenceError::InvalidTableBrowsePreference)
                ),
                "expected clean rejection for {json:?}"
            );
        }
        assert_eq!(
            decode_table_filters("{\"oops\"}")
                .expect_err("corrupt filters must fail")
                .to_string(),
            "table browse preference is invalid"
        );
    }

    #[test]
    fn cached_columns_codec_round_trips_field_combinations() {
        let columns = vec![
            cached_column("id", "bigint", false, "PRI", true),
            cached_column("", "", true, "", false),
            cached_column("café ☕", "varchar(\u{7})", true, "UNI \" \\", false),
            cached_column("flag", "tinyint", false, "MUL", true),
        ];
        let decoded =
            parse_cached_columns(&encode_cached_columns(&columns)).expect("columns re-parse");
        assert_eq!(decoded, columns);
        assert_eq!(encode_cached_columns(&[]), "[]");
        assert_eq!(parse_cached_columns("[]").expect("empty list"), Vec::new());
    }

    #[test]
    fn decode_cached_columns_rejects_malformed_input() {
        let malformed = [
            "",
            "[",
            "[{]",
            "[{}]",
            "[1]",
            "[{\"name\":\"id\"}]",
            "[{\"name\":\"id\",\"data_type\":\"int\",\"nullable\":\"yes\",\"column_key\":\"\",\"is_auto_increment\":false}]",
            "[{\"name\":\"id\",\"data_type\":\"int\",\"nullable\":true,\"column_key\":\"\",\"is_auto_increment\":null}]",
            "[{\"nam\":\"id\"}]",
            "[{\"name\":\"id\",\"data_type\":\"int\",\"nullable\":true,\"column_key\":\"\",\"is_auto_increment\":false}",
        ];
        for json in malformed {
            assert!(
                matches!(
                    decode_cached_columns(json),
                    Err(PersistenceError::InvalidTableSchemaCache)
                ),
                "expected clean rejection for {json:?}"
            );
        }
    }

    #[test]
    fn string_list_codec_round_trips_empties_duplicates_and_specials() {
        let lists = [
            vec![],
            vec![String::new()],
            vec![String::new(), String::new()],
            vec!["a".to_owned(), "a".to_owned(), "b".to_owned()],
            vec!["quote \" back \\ slash\nnewline\rreturn\ttab\u{1}control 🎉 café".to_owned()],
            vec!["/plain".to_owned()],
        ];
        for list in lists {
            assert_eq!(
                decode_string_list(&encode_string_list(&list)).expect("list re-parses"),
                list
            );
        }
    }

    #[test]
    fn decode_string_list_rejects_malformed_input_and_bad_escapes() {
        let malformed = [
            "",
            "[",
            "[,]",
            "[\"a\",]",
            "[\"a\" \"b\"]",
            "[\"a\",1]",
            "[null]",
            "[\"a\\\"]",
            "[\"a\\x\"]",
            "[\"\\u12g4\"]",
            "[\"\\ud83c\"]",
        ];
        for json in malformed {
            assert!(
                decode_string_list(json).is_err(),
                "expected clean rejection for {json:?}"
            );
        }
        assert_eq!(
            decode_string_list("[\"\\ud83c\\udf89\"]").expect("surrogate pair decodes"),
            vec!["🎉".to_owned()]
        );
    }

    #[test]
    fn decode_default_sort_rejects_corrupt_values_including_stored_rows(
    ) -> Result<(), PersistenceError> {
        assert_eq!(
            decode_default_sort("ascending\u{1}created_at").expect("valid sort"),
            TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Ascending,
            }
        );
        for corrupt in ["", "created_at", "sideways\u{1}created_at"] {
            assert!(
                matches!(
                    decode_default_sort(corrupt),
                    Err(PersistenceError::InvalidDefaultSort)
                ),
                "expected clean rejection for {corrupt:?}"
            );
        }

        let mut store = PersistentStore::open_in_memory()?;
        store.settings().write_default_sort(&TableSort {
            column: "created_at".to_owned(),
            direction: SortDirection::Descending,
        })?;
        store.connection().execute(
            "UPDATE app_settings SET value = 'garbage' WHERE key = ?1",
            [DEFAULT_SORT_SETTING_KEY],
        )?;
        assert!(matches!(
            store.settings().read_default_sort(),
            Err(PersistenceError::InvalidDefaultSort)
        ));
        Ok(())
    }

    #[test]
    fn table_browse_preferences_corrupt_rows_return_clean_errors() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &[browse_filter("status", FilterOperator::Equal, Some("open"))],
            Some(&TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Ascending,
            }),
        )?;

        store.connection().execute(
            "UPDATE table_browse_preferences SET filters_json = '[broken'",
            [],
        )?;
        assert!(matches!(
            store
                .table_browse_preferences()
                .load(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::InvalidTableBrowsePreference)
        ));

        store.connection().execute(
            "UPDATE table_browse_preferences SET filters_json = '[]', sort_direction = 'sideways'",
            [],
        )?;
        assert!(matches!(
            store
                .table_browse_preferences()
                .load(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::InvalidTableBrowsePreference)
        ));
        Ok(())
    }

    #[test]
    fn table_browse_preferences_are_isolated_per_profile_database_and_table(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let first = recent_profile("profile-a");
        let second = recent_profile("profile-b");
        store
            .connection_profiles()
            .save(&first, &CleartextCredential::new(""))?;
        store
            .connection_profiles()
            .save(&second, &CleartextCredential::new(""))?;

        let first_filters = vec![browse_filter("status", FilterOperator::Equal, Some("open"))];
        let second_filters = vec![browse_filter(
            "region",
            FilterOperator::Contains,
            Some("us"),
        )];
        store.table_browse_preferences().save(
            first.id(),
            "tenant_a",
            "orders",
            &first_filters,
            None,
        )?;
        store.table_browse_preferences().save(
            second.id(),
            "tenant_a",
            "orders",
            &second_filters,
            None,
        )?;

        assert_eq!(
            store
                .table_browse_preferences()
                .load(first.id(), "tenant_a", "orders")?
                .expect("first preference")
                .filters(),
            first_filters.as_slice()
        );
        assert_eq!(
            store
                .table_browse_preferences()
                .load(second.id(), "tenant_a", "orders")?
                .expect("second preference")
                .filters(),
            second_filters.as_slice()
        );
        assert_eq!(
            store
                .table_browse_preferences()
                .load(first.id(), "tenant_b", "orders")?,
            None
        );
        assert_eq!(
            store
                .table_browse_preferences()
                .load(first.id(), "tenant_a", "customers")?,
            None
        );
        Ok(())
    }

    #[test]
    fn storage_mode_mappings_round_trip_every_variant() {
        for (mode, stored) in [
            (AccessMode::ReadOnly, "read_only"),
            (AccessMode::ReadWrite, "read_write"),
        ] {
            assert_eq!(access_mode_to_storage(mode), stored);
            assert_eq!(access_mode_from_storage(stored), Ok(mode));
        }
        for (mode, stored) in [
            (TlsMode::Disabled, "disabled"),
            (TlsMode::Preferred, "preferred"),
            (TlsMode::Required, "required"),
        ] {
            assert_eq!(tls_mode_to_storage(mode), stored);
            assert_eq!(tls_mode_from_storage(stored), Ok(mode));
        }
        for (direction, stored) in [
            (SortDirection::Ascending, "ascending"),
            (SortDirection::Descending, "descending"),
        ] {
            assert_eq!(sort_direction_to_storage(direction), stored);
            assert_eq!(sort_direction_from_storage(stored), Ok(direction));
        }
        let operators = [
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
        for (operator, stored) in operators {
            assert_eq!(filter_operator_to_storage(operator), stored);
            assert_eq!(filter_operator_from_storage(stored), Some(operator));
        }
        assert!(access_mode_from_storage("admin").is_err());
        assert!(tls_mode_from_storage("maybe").is_err());
        assert!(sort_direction_from_storage("sideways").is_err());
        assert_eq!(filter_operator_from_storage("regex"), None);
    }

    #[test]
    fn connection_profiles_round_trip_read_write_mode_and_every_tls_mode(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let combinations = [
            (TlsMode::Disabled, 3306),
            (TlsMode::Preferred, 3307),
            (TlsMode::Required, 3308),
        ];
        for (tls_mode, port) in combinations {
            let profile = ConnectionProfile::new(
                ConnectionProfileId::new(format!("rw-{port}")),
                format!("Read write {tls_mode:?}"),
                "db.example.test",
                port,
                "writer",
                AccessMode::ReadWrite,
                tls_mode,
                Some("tenant_rw".to_owned()),
            );
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))?;
            assert_eq!(
                store.connection_profiles().read(profile.id())?,
                Some(profile.clone())
            );
            assert_eq!(profile.access_mode(), AccessMode::ReadWrite);
        }
        Ok(())
    }

    #[test]
    fn saving_an_edited_profile_updates_its_stored_access_mode() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile_id = ConnectionProfileId::new("stage-profile");
        let original = ConnectionProfile::new(
            profile_id.clone(),
            "Stage",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadOnly,
            TlsMode::Preferred,
            None,
        );
        store
            .connection_profiles()
            .save(&original, &CleartextCredential::new("secret"))?;
        assert_eq!(
            store
                .connection_profiles()
                .read(&profile_id)?
                .map(|p| p.access_mode()),
            Some(AccessMode::ReadOnly)
        );

        let edited = ConnectionProfile::new(
            profile_id.clone(),
            "Stage",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadWrite,
            TlsMode::Preferred,
            None,
        );
        store
            .connection_profiles()
            .save(&edited, &CleartextCredential::new("secret"))?;

        let reloaded = store.connection_profiles().read(&profile_id)?;
        assert_eq!(
            reloaded.map(|p| p.access_mode()),
            Some(AccessMode::ReadWrite)
        );
        Ok(())
    }

    #[test]
    fn d1_profile_round_trips_engine_database_and_account_without_mysql_fields(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = ConnectionProfile::new_d1(
            ConnectionProfileId::new("profile-d1"),
            "shop1 prod",
            "shop1-prod",
            Some("0123456789abcdef0123456789abcdef".to_owned()),
            AccessMode::ReadWrite,
            Some("Clients".to_owned()),
        );

        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let reloaded = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("profile-d1"))?
            .expect("saved d1 profile");

        assert_eq!(reloaded.engine(), ConnectionEngine::D1);
        assert_eq!(reloaded.default_database(), Some("shop1-prod"));
        assert_eq!(
            reloaded.d1_account_id(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(reloaded.access_mode(), AccessMode::ReadWrite);
        assert_eq!(reloaded.folder(), Some("Clients"));
        assert_eq!(reloaded, profile);

        // A read-only D1 profile keeps round-tripping the other way, so the
        // persisted mode is authoritative rather than the D1 default.
        let read_only = ConnectionProfile::new_d1(
            ConnectionProfileId::new("profile-d1"),
            "shop1 prod",
            "shop1-prod",
            None,
            AccessMode::ReadOnly,
            None,
        );
        store
            .connection_profiles()
            .save(&read_only, &CleartextCredential::new(""))?;
        let reloaded = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("profile-d1"))?
            .expect("saved d1 profile");
        assert_eq!(reloaded.access_mode(), AccessMode::ReadOnly);
        Ok(())
    }

    #[test]
    fn existing_mysql_profiles_default_to_the_mysql_engine_after_migration_14(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("profile-mysql"),
            "Legacy",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadOnly,
            TlsMode::Required,
            None,
        );
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new("secret"))?;

        let reloaded = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("profile-mysql"))?
            .expect("saved mysql profile");

        assert_eq!(reloaded.engine(), ConnectionEngine::MySql);
        assert_eq!(reloaded.d1_account_id(), None);
        assert_eq!(reloaded, profile);
        Ok(())
    }

    #[test]
    fn connection_profile_debug_output_omits_password() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("profile-debug"),
            "Demo",
            "db.example.test",
            3306,
            "reader",
            AccessMode::ReadOnly,
            TlsMode::Required,
            None,
        );
        let password = CleartextCredential::new("debug-redaction-test-password");
        store.connection_profiles().save(&profile, &password)?;
        let listed = store.connection_profiles().list()?;
        assert_eq!(listed, vec![profile.clone()]);
        assert!(!format!("{profile:?}").contains(password.expose()));
        assert!(!format!("{:?}", listed[0]).contains(password.expose()));
        Ok(())
    }

    #[test]
    fn recent_database_names_are_validated_across_all_invalid_shapes(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        let max_length = "d".repeat(64);
        store.recent_databases().record(profile.id(), &max_length)?;
        assert_eq!(store.recent_databases().list(profile.id())?, [max_length]);

        for invalid in ["", " ".repeat(65).as_str(), "db\u{0}name", "\tleading"] {
            assert!(
                matches!(
                    store.recent_databases().record(profile.id(), invalid),
                    Err(PersistenceError::InvalidRecentDatabase)
                ),
                "expected rejection for {invalid:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn migration_plan_rejects_duplicate_and_noncontiguous_versions() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        for plan in [
            [
                Migration {
                    version: 1,
                    name: "first",
                    sql: "SELECT 1;",
                },
                Migration {
                    version: 1,
                    name: "duplicate",
                    sql: "SELECT 1;",
                },
            ],
            [
                Migration {
                    version: 1,
                    name: "first",
                    sql: "SELECT 1;",
                },
                Migration {
                    version: 3,
                    name: "gap",
                    sql: "SELECT 1;",
                },
            ],
        ] {
            assert!(matches!(
                store.migrate(&plan),
                Err(PersistenceError::InvalidMigrationPlan)
            ));
        }
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        Ok(())
    }

    #[test]
    fn catalog_caches_distinguish_empty_lists_from_missing_entries() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;

        assert_eq!(store.database_catalog_cache().read(profile.id())?, None);
        store
            .database_catalog_cache()
            .write(profile.id(), &[], true)?;
        assert_eq!(
            store.database_catalog_cache().read(profile.id())?,
            Some(CachedDatabaseCatalog {
                databases: vec![],
                has_more: true
            })
        );

        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            None
        );
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &[], true)?;
        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_a")?,
            Some(CachedTableCatalog {
                tables: vec![],
                has_more: true
            })
        );
        assert_eq!(
            store.table_catalog_cache().read(profile.id(), "tenant_b")?,
            None
        );
        Ok(())
    }

    fn usage_fixture(
        recorded_at: i64,
        kind: UsageEventKind,
        offset_bucket: Option<u8>,
        cache_hit: Option<bool>,
    ) -> UsageEvent {
        UsageEvent {
            recorded_at,
            kind,
            offset_bucket,
            page_size: Some(25),
            filter_count: Some(0),
            has_explicit_sort: Some(false),
            refresh: Some(false),
            cache_hit,
            tab_count: None,
            duration_ms: None,
            profile_name: None,
            database_name: None,
            table_name: None,
            sort_column: None,
            sort_indexed: None,
            limit_value: None,
            offset_value: None,
            filter_summary: None,
            sql_text: None,
        }
    }

    #[test]
    fn usage_events_schema_holds_only_approved_columns() -> Result<(), PersistenceError> {
        let store = PersistentStore::open_in_memory()?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        let names: Vec<String> = store
            .connection()
            .prepare("SELECT name FROM pragma_table_info('usage_events') ORDER BY cid")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(
            names,
            vec![
                "id",
                "recorded_at",
                "event_kind",
                "offset_bucket",
                "page_size",
                "filter_count",
                "has_explicit_sort",
                "refresh",
                "cache_hit",
                "tab_count",
                "duration_ms",
                "profile_name",
                "database_name",
                "table_name",
                "sort_column",
                "sort_indexed",
                "limit_value",
                "offset_value",
                "filter_summary",
                "sql_text",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
            "usage_events must never gain credential, host, port, or value columns"
        );
        Ok(())
    }

    #[test]
    fn usage_events_reject_unknown_kinds_and_out_of_range_buckets() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let mut invalid_page_size = usage_fixture(
            1_700_000_000,
            UsageEventKind::BrowsePage,
            Some(0),
            Some(false),
        );
        invalid_page_size.page_size = Some(30);
        assert!(matches!(
            store.usage_events().record_batch(&[invalid_page_size]),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        let mut invalid_bucket = usage_fixture(
            1_700_000_000,
            UsageEventKind::BrowsePage,
            Some(9),
            Some(false),
        );
        invalid_bucket.offset_bucket = Some(9);
        assert!(matches!(
            store.usage_events().record_batch(&[invalid_bucket]),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        let mut invalid_tabs = UsageEvent::minimal(1_700_000_000, UsageEventKind::SessionSummary);
        invalid_tabs.tab_count = Some(65);
        assert!(matches!(
            store.usage_events().record_batch(&[invalid_tabs]),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        let mut invalid_name = UsageEvent::minimal(1_700_000_000, UsageEventKind::BrowsePage);
        invalid_name.profile_name = Some("has\0nul".to_owned());
        assert!(matches!(
            store.usage_events().record_batch(&[invalid_name]),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        let mut oversized_sql = UsageEvent::minimal(1_700_000_000, UsageEventKind::QueryRun);
        oversized_sql.sql_text = Some("x".repeat(8193));
        assert!(matches!(
            store.usage_events().record_batch(&[oversized_sql]),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        assert_eq!(store.usage_events().row_count()?, 0);
        store
            .connection()
            .execute(
                "INSERT INTO usage_events(recorded_at, event_kind) VALUES (?1, 'tenant_table')",
                [1_700_000_000],
            )
            .map(|_| ())
            .map_err(PersistenceError::OperationFailed)
            .expect_err("CHECK must reject free-form kinds outside the fixed set");
        Ok(())
    }

    #[test]
    fn usage_events_report_flows_histogram_and_hit_rate() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let day = 86_400;
        let events = vec![
            usage_fixture(now - day, UsageEventKind::BrowsePage, Some(0), Some(false)),
            usage_fixture(now - day, UsageEventKind::BrowsePage, Some(0), Some(true)),
            usage_fixture(now - day, UsageEventKind::BrowsePage, Some(1), Some(false)),
            usage_fixture(
                now - 8 * day,
                UsageEventKind::BrowsePage,
                Some(2),
                Some(false),
            ),
            usage_fixture(
                now - 40 * day,
                UsageEventKind::BrowsePage,
                Some(2),
                Some(false),
            ),
            usage_fixture(now - day, UsageEventKind::TableOpen, None, None),
            usage_fixture(now - day, UsageEventKind::InspectorOpen, None, None),
            usage_fixture(now - day, UsageEventKind::QueryRun, None, None),
            usage_fixture(now - day, UsageEventKind::SessionProbe, None, Some(true)),
            usage_fixture(now - day, UsageEventKind::SessionProbe, None, Some(false)),
            usage_fixture(
                now - 100 * day,
                UsageEventKind::BrowsePage,
                Some(0),
                Some(false),
            ),
        ];
        assert_eq!(store.usage_events().record_batch(&events)?, events.len());

        let week = store.usage_events().flow_counts(now - 7 * day)?;
        let week_browse = week
            .iter()
            .find(|count| count.kind == UsageEventKind::BrowsePage)
            .expect("browse_page should be counted");
        assert_eq!(week_browse.count, 3);
        assert!(
            week.iter()
                .all(|count| count.kind != UsageEventKind::SessionSummary),
            "kinds outside the window must not appear"
        );

        let histogram = store.usage_events().offset_histogram(now - 7 * day)?;
        assert_eq!(histogram, vec![(0, 2), (1, 1)]);

        let (hits, total) = store
            .usage_events()
            .cache_hit_rate(UsageEventKind::SessionProbe, now - 7 * day)?;
        assert_eq!((hits, total), (1, 2));

        let month_histogram = store.usage_events().offset_histogram(now - 30 * day)?;
        assert_eq!(month_histogram, vec![(0, 2), (1, 1), (2, 1)]);
        Ok(())
    }

    #[test]
    fn usage_events_round_trip_names_and_derived_points() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let mut event = usage_fixture(
            1_800_000_000,
            UsageEventKind::BrowsePage,
            Some(2),
            Some(false),
        );
        event.profile_name = Some("analytics-ro".to_owned());
        event.database_name = Some("tenant_a".to_owned());
        event.table_name = Some("events".to_owned());
        event.sort_column = Some("time_created".to_owned());
        event.sort_indexed = Some(true);
        event.limit_value = Some(25);
        event.offset_value = Some(50);
        event.filter_summary = Some(r#"[{"c":"status","o":"Equal","v":true}]"#.to_owned());
        event.sql_text = Some("SELECT * FROM `events` LIMIT 26 OFFSET 50".to_owned());
        store.usage_events().record_batch(&[event])?;
        let row: (
            String,
            String,
            String,
            String,
            i64,
            i64,
            i64,
            String,
            String,
        ) = store.connection().query_row(
            "SELECT profile_name, database_name, table_name, sort_column,
                    sort_indexed, limit_value, offset_value,
                    filter_summary, sql_text
                 FROM usage_events",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )?;
        assert_eq!(
            row,
            (
                "analytics-ro".to_owned(),
                "tenant_a".to_owned(),
                "events".to_owned(),
                "time_created".to_owned(),
                1,
                25,
                50,
                r#"[{"c":"status","o":"Equal","v":true}]"#.to_owned(),
                "SELECT * FROM `events` LIMIT 26 OFFSET 50".to_owned(),
            )
        );
        Ok(())
    }

    #[test]
    fn usage_events_enforce_age_and_size_caps_oldest_first() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let day = 86_400;
        let old = UsageEvent::minimal(now - 91 * day, UsageEventKind::BrowsePage);
        let fresh = UsageEvent::minimal(now, UsageEventKind::BrowsePage);
        store.usage_events().record_batch(&[old, fresh])?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_age, 1);
        assert_eq!(stats.deleted_by_size, 0);
        assert_eq!(store.usage_events().row_count()?, 1);

        let overflow = usize::try_from(MAX_USAGE_EVENT_ROWS + 10).unwrap_or(usize::MAX);
        let batch = vec![UsageEvent::minimal(now, UsageEventKind::QueryRun); overflow];
        store.usage_events().record_batch(&batch)?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert!(
            store.usage_events().row_count()?
                <= u64::try_from(MAX_USAGE_EVENT_ROWS).unwrap_or(u64::MAX)
        );
        assert_eq!(
            stats.deleted_by_age + stats.deleted_by_size,
            (overflow + 1) as u64 - store.usage_events().row_count()?,
        );
        let oldest: i64 = store.connection().query_row(
            "SELECT MIN(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            oldest, now,
            "size pruning must remove the oldest rows first"
        );
        Ok(())
    }

    #[test]
    fn usage_events_size_cap_accounts_for_raw_sql_bytes() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let mut fat = UsageEvent::minimal(now - 10, UsageEventKind::QueryRun);
        fat.sql_text = Some("x".repeat(8000));
        let mut thin = UsageEvent::minimal(now, UsageEventKind::QueryRun);
        thin.sql_text = Some("SELECT 1".to_owned());
        // ~22.7 MiB of raw-SQL rows: over budget, but one 1000-row prune pass
        // brings the table back under while the newest rows survive.
        let batch = vec![fat; 2800];
        store.usage_events().record_batch(&batch)?;
        store
            .usage_events()
            .record_batch(std::slice::from_ref(&thin))?;
        assert!(
            store.usage_events().estimated_bytes()?
                > u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(u64::MAX)
        );
        store.usage_events().enforce_retention(now)?;
        assert!(
            store.usage_events().estimated_bytes()?
                <= u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(0)
        );
        let remaining: u64 = store.usage_events().row_count()?;
        assert!(
            remaining > 0,
            "newest rows must survive byte-budget pruning"
        );
        let newest: i64 = store.connection().query_row(
            "SELECT MAX(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(newest, now);
        Ok(())
    }

    #[test]
    fn usage_retention_age_cap_removes_only_rows_older_than_cutoff() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let day = 86_400;
        let cutoff = now - MAX_USAGE_EVENT_AGE_DAYS * day;
        // Oldest first so row ids track age; the two rows exactly on the
        // cutoff must survive because pruning deletes `recorded_at < cutoff`.
        let ages = [
            now - 100 * day,
            now - 100 * day,
            now - 91 * day,
            now - 91 * day,
            cutoff,
            cutoff,
            now - 89 * day,
            now,
            now,
        ];
        let events: Vec<UsageEvent> = ages
            .iter()
            .map(|recorded_at| {
                usage_fixture(
                    *recorded_at,
                    UsageEventKind::BrowsePage,
                    Some(0),
                    Some(false),
                )
            })
            .collect();
        store.usage_events().record_batch(&events)?;

        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_age, 4);
        assert_eq!(stats.deleted_by_size, 0);

        let survivors: Vec<i64> = store
            .connection()
            .prepare("SELECT recorded_at FROM usage_events ORDER BY id ASC")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(survivors, vec![cutoff, cutoff, now - 89 * day, now, now]);
        let oldest: i64 = store.connection().query_row(
            "SELECT MIN(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(oldest, cutoff);
        assert!(
            store.usage_events().estimated_bytes()?
                <= u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(u64::MAX)
        );
        Ok(())
    }

    #[test]
    fn usage_retention_size_cap_deletes_exact_batch_count() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        // Each row costs 96 estimated bytes + 4000 text bytes = 4096 bytes.
        // 5121 rows estimate to 20_975_616 bytes, exactly one 1000-row pass
        // over the 20_971_520 budget, so the run must delete exactly 1000.
        let seeded: usize = 5121;
        let events: Vec<UsageEvent> = (0..seeded)
            .map(|index| {
                let mut event = UsageEvent::minimal(
                    now - i64::try_from(seeded - index).unwrap_or(0),
                    UsageEventKind::QueryRun,
                );
                event.sql_text = Some("x".repeat(4000));
                event
            })
            .collect();
        store.usage_events().record_batch(&events)?;
        assert!(
            store.usage_events().estimated_bytes()?
                > u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(u64::MAX)
        );

        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_age, 0);
        assert_eq!(stats.deleted_by_size, 1000);
        assert_eq!(
            store.usage_events().row_count()?,
            u64::try_from(seeded - 1000).unwrap_or(0)
        );
        assert!(
            store.usage_events().estimated_bytes()?
                <= u64::try_from(MAX_USAGE_EVENTS_BYTES).unwrap_or(u64::MAX)
        );
        // The newest rows survive and the oldest 1000 are gone.
        let oldest: i64 = store.connection().query_row(
            "SELECT MIN(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(oldest, now - i64::try_from(seeded - 1000).unwrap_or(0));
        let newest: i64 = store.connection().query_row(
            "SELECT MAX(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(newest, now - 1);
        Ok(())
    }

    /// Recomputes the usage-table estimate without touching the production
    /// SQL text: `IFNULL` instead of `COALESCE`, reversed column order.
    fn independent_usage_estimate(store: &PersistentStore) -> Result<u64, PersistenceError> {
        let (rows, text_bytes): (i64, i64) = store.connection().query_row(
            "SELECT COUNT(*), COALESCE(SUM(
                LENGTH(IFNULL(sql_text, '')) + LENGTH(IFNULL(filter_summary, '')) +
                LENGTH(IFNULL(sort_column, '')) + LENGTH(IFNULL(table_name, '')) +
                LENGTH(IFNULL(database_name, '')) + LENGTH(IFNULL(profile_name, ''))
            ), 0) FROM usage_events",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(u64::try_from(rows)
            .unwrap_or(0)
            .saturating_mul(u64::try_from(USAGE_EVENT_ESTIMATED_ROW_BYTES).unwrap_or(0))
            .saturating_add(u64::try_from(text_bytes).unwrap_or(0)))
    }

    #[test]
    fn usage_retention_estimate_matches_rescan_after_row_overflow_prune(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let overflow = usize::try_from(MAX_USAGE_EVENT_ROWS + 10).unwrap_or(usize::MAX);
        let batch = vec![UsageEvent::minimal(now, UsageEventKind::QueryRun); overflow];
        store.usage_events().record_batch(&batch)?;

        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_size, 10);
        assert_eq!(
            store.usage_events().row_count()?,
            u64::try_from(MAX_USAGE_EVENT_ROWS).unwrap_or(0)
        );
        assert_eq!(
            store.usage_events().estimated_bytes()?,
            independent_usage_estimate(&store)?
        );
        Ok(())
    }

    #[test]
    fn usage_retention_estimate_matches_rescan_after_byte_budget_prune(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        // 2600 rows at 8096 estimated bytes each: over budget but far below
        // the row cap, so only byte-budget passes run (exactly one of 1000).
        let mut fat = UsageEvent::minimal(now, UsageEventKind::QueryRun);
        fat.sql_text = Some("x".repeat(8000));
        let batch = vec![fat; 2600];
        store.usage_events().record_batch(&batch)?;

        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_age, 0);
        assert_eq!(stats.deleted_by_size, 1000);
        assert_eq!(
            store.usage_events().estimated_bytes()?,
            independent_usage_estimate(&store)?
        );
        Ok(())
    }

    #[test]
    fn usage_retention_bytes_reclaimed_scales_with_deleted_rows() -> Result<(), PersistenceError> {
        let per_row = u64::try_from(USAGE_EVENT_ESTIMATED_ROW_BYTES).unwrap_or(0);
        let now = 1_800_000_000;
        let day = 86_400;

        // Age-only prune.
        let mut store = PersistentStore::open_in_memory()?;
        let mut events = vec![UsageEvent::minimal(now - 91 * day, UsageEventKind::BrowsePage); 3];
        events.push(UsageEvent::minimal(now, UsageEventKind::BrowsePage));
        events.push(UsageEvent::minimal(now, UsageEventKind::BrowsePage));
        store.usage_events().record_batch(&events)?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!((stats.deleted_by_age, stats.deleted_by_size), (3, 0));
        assert_eq!(
            stats.bytes_reclaimed_estimate,
            (stats.deleted_by_age + stats.deleted_by_size).saturating_mul(per_row)
        );

        // Size-only prune: 3000 rows at 8096 estimated bytes each need exactly
        // one 1000-row pass to return under budget.
        let mut store = PersistentStore::open_in_memory()?;
        let mut fat = UsageEvent::minimal(now, UsageEventKind::QueryRun);
        fat.sql_text = Some("x".repeat(8000));
        store.usage_events().record_batch(&vec![fat; 3000])?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!((stats.deleted_by_age, stats.deleted_by_size), (0, 1000));
        assert_eq!(
            stats.bytes_reclaimed_estimate,
            (stats.deleted_by_age + stats.deleted_by_size).saturating_mul(per_row)
        );

        // Mixed prune: 5 stale rows plus the same over-budget fat table.
        let mut store = PersistentStore::open_in_memory()?;
        let mut events = vec![UsageEvent::minimal(now - 91 * day, UsageEventKind::BrowsePage); 5];
        let mut fat = UsageEvent::minimal(now, UsageEventKind::QueryRun);
        fat.sql_text = Some("x".repeat(8000));
        events.extend(vec![fat; 3000]);
        store.usage_events().record_batch(&events)?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!((stats.deleted_by_age, stats.deleted_by_size), (5, 1000));
        assert_eq!(
            stats.bytes_reclaimed_estimate,
            (stats.deleted_by_age + stats.deleted_by_size).saturating_mul(per_row)
        );
        Ok(())
    }

    #[test]
    fn usage_retention_byte_budget_prunes_in_bounded_batches() -> Result<(), PersistenceError> {
        // Trade-off note: forcing all 64 passes to run would need more than
        // 64 * 1000 deletions without reaching the budget. Even at the
        // widest row (~12_736 text bytes + 96 estimate ~= 12_832 bytes) the
        // table would hold only ~12.8 MiB after 64 passes, so staying over
        // budget requires 65_635+ seeded rows, i.e. 500+ MiB of fixture
        // text. Instead this pins the batch bound directly: a seed needing
        // more than 1000 deletions must lose exactly 1000 rows per pass,
        // never the whole overflow in one unbounded delete.
        let mut store = PersistentStore::open_in_memory()?;
        let now = 1_800_000_000;
        let seeded: usize = 3000;
        let events: Vec<UsageEvent> = (0..seeded)
            .map(|index| {
                let mut event = UsageEvent::minimal(
                    now - i64::try_from(seeded - index).unwrap_or(0),
                    UsageEventKind::QueryRun,
                );
                event.sql_text = Some("x".repeat(8000));
                event
            })
            .collect();
        store.usage_events().record_batch(&events)?;

        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_size, 1000);
        assert!(stats.deleted_by_size <= 64 * 1000);
        assert_eq!(
            store.usage_events().row_count()?,
            u64::try_from(seeded - 1000).unwrap_or(0)
        );
        let oldest: i64 = store.connection().query_row(
            "SELECT MIN(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(oldest, now - i64::try_from(seeded - 1000).unwrap_or(0));
        let newest: i64 = store.connection().query_row(
            "SELECT MAX(recorded_at) FROM usage_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(newest, now - 1);

        // A table already under budget terminates without deleting anything.
        let mut store = PersistentStore::open_in_memory()?;
        store.usage_events().record_batch(&[
            UsageEvent::minimal(now, UsageEventKind::BrowsePage),
            UsageEvent::minimal(now, UsageEventKind::TableOpen),
        ])?;
        let stats = store.usage_events().enforce_retention(now)?;
        assert_eq!(stats.deleted_by_age, 0);
        assert_eq!(stats.deleted_by_size, 0);
        assert_eq!(store.usage_events().row_count()?, 2);
        Ok(())
    }

    #[test]
    fn usage_record_batch_reuses_cached_statement_across_calls() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let mut first = usage_fixture(
            1_800_000_000,
            UsageEventKind::BrowsePage,
            Some(1),
            Some(false),
        );
        first.profile_name = Some("analytics-ro".to_owned());
        first.database_name = Some("tenant_a".to_owned());
        first.table_name = Some("events".to_owned());
        first.filter_summary = Some(r#"[{"c":"status","o":"Equal"}]"#.to_owned());
        let mut second =
            usage_fixture(1_800_000_001, UsageEventKind::FilterApply, None, Some(true));
        second.sort_column = Some("created_at".to_owned());
        second.sort_indexed = Some(true);
        second.limit_value = Some(25);

        assert_eq!(
            store
                .usage_events()
                .record_batch(&[first.clone(), second.clone()])?,
            2
        );
        assert_eq!(store.usage_events().record_batch(&[])?, 0);

        let mut third = UsageEvent::minimal(1_800_000_002, UsageEventKind::TableOpen);
        third.table_name = Some("placements".to_owned());
        let mut fourth = UsageEvent::minimal(1_800_000_003, UsageEventKind::QueryRun);
        fourth.sql_text = Some("SELECT 1".to_owned());
        assert_eq!(store.usage_events().record_batch(&[third.clone()])?, 1);
        assert_eq!(store.usage_events().record_batch(&[fourth.clone()])?, 1);

        let fifth = usage_fixture(
            1_800_000_004,
            UsageEventKind::SessionProbe,
            None,
            Some(true),
        );
        assert_eq!(
            store
                .usage_events()
                .record_batch(std::slice::from_ref(&fifth))?,
            1
        );

        assert_eq!(store.usage_events().row_count()?, 5);
        let mut round_tripped = store.usage_events().recent_events(100)?;
        round_tripped.reverse();
        assert_eq!(round_tripped, vec![first, second, third, fourth, fifth]);
        Ok(())
    }

    #[test]
    fn migrate_at_current_version_is_repeatable_noop_preserving_data(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let key = SettingKey::new("noop.probe");
        store
            .settings()
            .write(&key, &SettingValue::new("retained"))?;
        store.connection().execute(
            "CREATE TABLE migrate_noop_probe(id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
            [],
        )?;
        store.connection().execute(
            "INSERT INTO migrate_noop_probe(id, note) VALUES (1, 'keep me')",
            [],
        )?;
        let version = store.schema_version()?;

        store.migrate(APP_MIGRATIONS)?;
        store.migrate(APP_MIGRATIONS)?;

        assert_eq!(store.schema_version()?, version);
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        assert_eq!(
            store.settings().read(&key)?,
            Some(SettingValue::new("retained"))
        );
        let note: String = store.connection().query_row(
            "SELECT note FROM migrate_noop_probe WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(note, "keep me");
        Ok(())
    }

    #[test]
    fn migrate_rejects_newer_schema_without_touching_store() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store.connection().execute(
            "CREATE TABLE migrate_newer_probe(id INTEGER PRIMARY KEY, note TEXT NOT NULL)",
            [],
        )?;
        store.connection().execute(
            "INSERT INTO migrate_newer_probe(id, note) VALUES (1, 'keep me')",
            [],
        )?;
        let unsupported_version = CURRENT_SCHEMA_VERSION + 1;
        store
            .connection()
            .pragma_update(None, "user_version", unsupported_version)?;

        assert!(matches!(
            store.migrate(APP_MIGRATIONS),
            Err(PersistenceError::UnsupportedSchema { found, supported })
                if found == unsupported_version && supported == CURRENT_SCHEMA_VERSION
        ));
        // The failed migrate must leave the store exactly as it found it.
        assert_eq!(store.schema_version()?, unsupported_version);
        let note: String = store.connection().query_row(
            "SELECT note FROM migrate_newer_probe WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(note, "keep me");
        Ok(())
    }

    fn seed_profile(store: &mut PersistentStore, id: &str) -> Result<(), PersistenceError> {
        store
            .connection_profiles()
            .save(&recent_profile(id), &CleartextCredential::new(""))
    }

    #[test]
    fn pinned_tables_are_ordered_idempotent_scoped_and_cascade() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        seed_profile(&mut store, "profile-a")?;
        seed_profile(&mut store, "profile-b")?;
        let a = ConnectionProfileId::new("profile-a");
        let b = ConnectionProfileId::new("profile-b");

        store.pinned_tables().add(&a, "tenant", "candidates")?;
        store.pinned_tables().add(&a, "tenant", "placements")?;
        store.pinned_tables().add(&a, "tenant", "candidates")?;
        store.pinned_tables().add(&a, "other", "jobs")?;
        store.pinned_tables().add(&b, "tenant", "invoices")?;

        let pins = store.pinned_tables().list(&a, "tenant")?;
        assert_eq!(
            pins.iter()
                .map(|pin| pin.table_name.as_str())
                .collect::<Vec<_>>(),
            ["candidates", "placements"],
            "pins keep insertion order and re-pinning is a no-op"
        );
        assert_eq!(store.pinned_tables().list(&a, "other")?.len(), 1);
        assert_eq!(store.pinned_tables().list(&b, "tenant")?.len(), 1);
        assert_eq!(store.pinned_tables().list(&a, "missing")?.len(), 0);

        assert!(store.pinned_tables().remove(&a, "tenant", "candidates")?);
        assert!(!store.pinned_tables().remove(&a, "tenant", "candidates")?);
        assert_eq!(store.pinned_tables().list(&a, "tenant")?.len(), 1);

        store.connection_profiles().delete(&a)?;
        assert!(store.pinned_tables().list(&a, "tenant")?.is_empty());
        assert!(store.pinned_tables().list(&a, "other")?.is_empty());
        assert_eq!(store.pinned_tables().list(&b, "tenant")?.len(), 1);
        Ok(())
    }

    #[test]
    fn pinned_tables_reject_invalid_names_and_survive_reopen() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let a = ConnectionProfileId::new("profile-a");
        {
            let mut store = PersistentStore::open_file(&path)?;
            seed_profile(&mut store, "profile-a")?;
            for (db, table) in [
                ("", "t"),
                (" db", "t"),
                ("db", ""),
                ("db", " t "),
                ("db\0x", "t"),
            ] {
                assert!(matches!(
                    store.pinned_tables().add(&a, db, table),
                    Err(PersistenceError::InvalidPinnedTable)
                ));
            }
            store.pinned_tables().add(&a, "tenant", "candidates")?;
            assert_eq!(store.pinned_tables().list(&a, "tenant")?.len(), 1);
        }
        let mut reopened = PersistentStore::open_file(&path)?;
        assert_eq!(
            reopened.pinned_tables().list(&a, "tenant")?.len(),
            1,
            "pins persist across reopen"
        );
        Ok(())
    }

    #[test]
    fn saved_snippets_round_trip_upsert_delete_and_validate() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store.saved_snippets().save(
            "s1",
            "Active candidates",
            "SELECT * FROM candidates WHERE active = 1;",
        )?;
        store
            .saved_snippets()
            .save("s2", "Placements", "SELECT 1;")?;
        let all = store.saved_snippets().list()?;
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "Active candidates");
        assert_eq!(all[1].id, "s2");

        store.saved_snippets().save("s1", "Renamed", "SELECT 2;")?;
        let all = store.saved_snippets().list()?;
        assert_eq!(all.len(), 2, "upsert does not duplicate");
        let renamed = all
            .iter()
            .find(|snippet| snippet.id == "s1")
            .expect("s1 exists");
        assert_eq!(renamed.name, "Renamed");
        assert_eq!(renamed.sql, "SELECT 2;");

        assert!(store.saved_snippets().delete("s2")?);
        assert!(!store.saved_snippets().delete("s2")?);
        assert_eq!(store.saved_snippets().list()?.len(), 1);

        for (id, name, sql) in [
            ("", "n", "SELECT 1;"),
            ("s", "", "SELECT 1;"),
            ("s", " n", "SELECT 1;"),
            ("s", "n", ""),
            ("s\0x", "n", "SELECT 1;"),
        ] {
            assert!(matches!(
                store.saved_snippets().save(id, name, sql),
                Err(PersistenceError::InvalidSavedSnippet)
            ));
        }
        Ok(())
    }

    #[test]
    fn saved_snippets_evict_oldest_not_newest_when_cap_exceeded() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let overflow = 3;
        let total = MAX_SAVED_SNIPPETS + overflow;
        for i in 0..total {
            let id = format!("snippet-{i:04}");
            store
                .saved_snippets()
                .save(&id, &format!("Name {i:04}"), "SELECT 1;")?;
            // The clock has second resolution, so pin an explicit, strictly
            // increasing created_at to make "oldest" unambiguous here.
            store.connection().execute(
                "UPDATE saved_snippets SET created_at = ?1 WHERE snippet_id = ?2",
                rusqlite::params![
                    i64::try_from(i).expect("test index fits in i64"),
                    id.as_str()
                ],
            )?;
        }

        let all = store.saved_snippets().list()?;
        assert_eq!(all.len(), MAX_SAVED_SNIPPETS);
        let surviving: std::collections::HashSet<&str> =
            all.iter().map(|snippet| snippet.id.as_str()).collect();
        for i in 0..overflow {
            assert!(
                !surviving.contains(format!("snippet-{i:04}").as_str()),
                "oldest snippet {i} must be evicted"
            );
        }
        for i in overflow..total {
            assert!(
                surviving.contains(format!("snippet-{i:04}").as_str()),
                "newest snippet {i} must survive"
            );
        }
        Ok(())
    }

    #[test]
    fn color_tags_validate_persist_and_cascade() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        seed_profile(&mut store, "prod")?;
        seed_profile(&mut store, "preprod")?;
        let prod = ConnectionProfileId::new("prod");
        let preprod = ConnectionProfileId::new("preprod");

        assert!(is_valid_color_tag("red"));
        assert!(!is_valid_color_tag("neon-laser"));

        assert_eq!(store.connection_color_tags().get(&prod)?, None);
        store.connection_color_tags().set(&prod, "red")?;
        store.connection_color_tags().set(&preprod, "green")?;
        assert_eq!(
            store.connection_color_tags().get(&prod)?.as_deref(),
            Some("red")
        );
        store.connection_color_tags().set(&prod, "blue")?;
        assert_eq!(
            store.connection_color_tags().get(&prod)?.as_deref(),
            Some("blue")
        );

        let all = store.connection_color_tags().list_all()?;
        assert_eq!(all.len(), 2);
        assert!(all.contains(&ColorTagAssignment {
            profile_id: prod.clone(),
            color: "blue".into(),
        }));
        assert!(all.contains(&ColorTagAssignment {
            profile_id: preprod.clone(),
            color: "green".into(),
        }));

        assert!(matches!(
            store.connection_color_tags().set(&prod, "neon-laser"),
            Err(PersistenceError::InvalidColorTag)
        ));

        assert!(store.connection_color_tags().remove(&prod)?);
        assert_eq!(store.connection_color_tags().get(&prod)?, None);
        store.connection_color_tags().set(&preprod, "green")?;
        store.connection_profiles().delete(&preprod)?;
        assert_eq!(store.connection_color_tags().list_all()?.len(), 0);
        Ok(())
    }

    #[test]
    fn environment_labels_round_trip_validate_clear_and_cascade() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        seed_profile(&mut store, "prod")?;
        seed_profile(&mut store, "stage")?;
        let prod = ConnectionProfileId::new("prod");
        let stage = ConnectionProfileId::new("stage");

        assert!(is_valid_environment_label("production"));
        assert!(!is_valid_environment_label("unset"));
        assert!(!is_valid_environment_label("PRODUCTION"));

        assert_eq!(store.connection_environments().get(&prod)?, None);
        store.connection_environments().set(&prod, "production")?;
        store.connection_environments().set(&stage, "staging")?;
        assert_eq!(
            store.connection_environments().get(&prod)?.as_deref(),
            Some("production")
        );
        store.connection_environments().set(&prod, "dev")?;
        assert_eq!(
            store.connection_environments().get(&prod)?.as_deref(),
            Some("dev")
        );

        let all = store.connection_environments().list_all()?;
        assert_eq!(all.len(), 2);
        assert!(all.contains(&EnvironmentLabelAssignment {
            profile_id: prod.clone(),
            environment: "dev".into(),
        }));

        assert!(matches!(
            store
                .connection_environments()
                .set(&prod, "production-read-only"),
            Err(PersistenceError::InvalidEnvironmentLabel)
        ));
        assert!(matches!(
            store
                .connection_environments()
                .set(&ConnectionProfileId::new(""), "dev"),
            Err(PersistenceError::InvalidEnvironmentLabel)
        ));

        assert!(store.connection_environments().remove(&prod)?);
        assert_eq!(store.connection_environments().get(&prod)?, None);
        assert!(!store.connection_environments().remove(&prod)?);
        store.connection_environments().set(&stage, "staging")?;
        store.connection_profiles().delete(&stage)?;
        assert!(store.connection_environments().list_all()?.is_empty());
        Ok(())
    }

    #[test]
    fn environment_label_never_changes_explicit_access_mode() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = ConnectionProfile::new(
            ConnectionProfileId::new("rw-profile"),
            "Read write",
            "db.example.test",
            3306,
            "writer",
            AccessMode::ReadWrite,
            TlsMode::Required,
            None,
        );
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new("secret"))?;
        let id = ConnectionProfileId::new("rw-profile");
        store.connection_environments().set(&id, "production")?;
        let reloaded = store
            .connection_profiles()
            .read(&id)?
            .expect("profile exists");
        assert_eq!(reloaded.access_mode(), AccessMode::ReadWrite);
        assert_eq!(reloaded, profile);
        store.connection_environments().remove(&id)?;
        let still = store
            .connection_profiles()
            .read(&id)?
            .expect("profile exists");
        assert_eq!(still.access_mode(), AccessMode::ReadWrite);
        Ok(())
    }

    #[test]
    fn migration_17_to_18_adds_environment_labels_idempotently() -> Result<(), PersistenceError> {
        let connection =
            rusqlite::Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        for migration in &APP_MIGRATIONS[..17] {
            connection.execute_batch(migration.sql)?;
        }
        connection.pragma_update(None, "user_version", 17)?;
        connection.execute_batch(
            "INSERT INTO connection_profiles(
                 profile_id, name, host, port, username, access_mode, tls_mode,
                 default_database, folder, engine, d1_account_id
             ) VALUES ('legacy', 'Legacy', 'db.internal', 3306, 'reader',
                       'read_only', 'required', 'tenant', NULL, 'mysql', NULL);",
        )?;
        let mut store = PersistentStore { connection };
        store.migrate(APP_MIGRATIONS)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);
        store.migrate(APP_MIGRATIONS)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);

        let profile = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("legacy"))?
            .expect("legacy profile survived migration");
        assert_eq!(profile.name(), "Legacy");
        assert_eq!(profile.access_mode(), AccessMode::ReadOnly);

        let id = ConnectionProfileId::new("legacy");
        store.connection_environments().set(&id, "production")?;
        assert_eq!(
            store.connection_environments().get(&id)?.as_deref(),
            Some("production")
        );
        store.connection_profiles().delete(&id)?;
        assert!(store.connection_environments().list_all()?.is_empty());
        Ok(())
    }

    #[test]
    fn migration_15_to_17_preserves_existing_profile_data() -> Result<(), PersistenceError> {
        let connection =
            rusqlite::Connection::open_in_memory().map_err(PersistenceError::OpenFailed)?;
        for migration in &APP_MIGRATIONS[..14] {
            connection.execute_batch(migration.sql)?;
        }
        connection.pragma_update(None, "user_version", 14)?;
        connection.execute_batch(
            "INSERT INTO connection_profiles(
                 profile_id, name, host, port, username, access_mode, tls_mode,
                 default_database, folder, engine, d1_account_id
             ) VALUES ('legacy', 'Legacy', 'db.internal', 3306, 'reader',
                       'read_only', 'required', 'tenant', NULL, 'mysql', NULL);",
        )?;
        let mut store = PersistentStore { connection };
        store.migrate(APP_MIGRATIONS)?;
        assert_eq!(store.schema_version()?, CURRENT_SCHEMA_VERSION);

        let profile = store
            .connection_profiles()
            .read(&ConnectionProfileId::new("legacy"))?
            .expect("legacy profile survived migration");
        assert_eq!(profile.name(), "Legacy");
        store
            .pinned_tables()
            .add(&ConnectionProfileId::new("legacy"), "tenant", "candidates")?;
        store.saved_snippets().save("s1", "Q", "SELECT 1;")?;
        store
            .connection_color_tags()
            .set(&ConnectionProfileId::new("legacy"), "purple")?;
        assert_eq!(
            store
                .pinned_tables()
                .list(&ConnectionProfileId::new("legacy"), "tenant")?
                .len(),
            1
        );
        assert_eq!(store.saved_snippets().list()?.len(), 1);
        assert_eq!(store.connection_color_tags().list_all()?.len(), 1);
        Ok(())
    }

    #[test]
    fn domain_component_and_sqlite_error_conversion_are_stable() {
        assert_eq!(domain_component(), my_dbms_domain::COMPONENT_NAME);
        let error = PersistenceError::from(rusqlite::Error::InvalidQuery);
        assert!(matches!(error, PersistenceError::OperationFailed(_)));
        assert_eq!(error.to_string(), "persistent state operation failed");
    }

    #[test]
    fn data_version_changes_when_another_connection_commits() -> Result<(), PersistenceError> {
        let directory = tempfile::tempdir().map_err(|_| PersistenceError::InvalidMigrationPlan)?;
        let path = directory.path().join("state.sqlite");
        let mut store = PersistentStore::open_file(&path)?;
        let before = store.data_version()?;
        let writer = Connection::open(&path).map_err(PersistenceError::OpenFailed)?;
        writer.execute(
            "INSERT INTO app_settings(key, value) VALUES ('external.write', '1')",
            [],
        )?;
        let after = store.data_version()?;
        assert_ne!(
            before, after,
            "an external commit must advance data_version"
        );
        assert_eq!(
            store.settings().read(&SettingKey::new("external.write"))?,
            Some(SettingValue::new("1"))
        );
        Ok(())
    }

    #[test]
    fn settings_reject_corrupt_stored_values() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store.settings().write(
            &SettingKey::new(DEFAULT_PAGE_SIZE_SETTING_KEY),
            &SettingValue::new("30"),
        )?;
        assert!(matches!(
            store.settings().read_default_page_size(),
            Err(PersistenceError::InvalidDefaultPageSize)
        ));
        store.settings().write(
            &SettingKey::new(DEFAULT_PAGE_SIZE_SETTING_KEY),
            &SettingValue::new("not-a-number"),
        )?;
        assert!(matches!(
            store.settings().read_default_page_size(),
            Err(PersistenceError::InvalidDefaultPageSize)
        ));

        for (key, read) in [
            (CONNECT_TIMEOUT_SETTING_KEY, 0),
            (QUERY_TIMEOUT_SETTING_KEY, 1),
        ] {
            for raw in ["not-a-number", "0", "601"] {
                store
                    .settings()
                    .write(&SettingKey::new(key), &SettingValue::new(raw))?;
                let result = if read == 0 {
                    store.settings().read_connect_timeout_secs().map(|_| ())
                } else {
                    store.settings().read_query_timeout_secs().map(|_| ())
                };
                assert!(
                    matches!(
                        result,
                        Err(PersistenceError::InvalidConnectTimeout
                            | PersistenceError::InvalidQueryTimeout)
                    ),
                    "stored value {raw:?} for {key} must be rejected"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn with_transaction_rolls_back_operation_errors_and_failed_commits(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let operation_error: Result<(), PersistenceError> = store.with_transaction(|transaction| {
            transaction.execute(
                "INSERT INTO app_settings(key, value) VALUES ('tx.rollback', 'v')",
                [],
            )?;
            Err(PersistenceError::InvalidMigrationPlan)
        });
        assert!(matches!(
            operation_error,
            Err(PersistenceError::InvalidMigrationPlan)
        ));
        assert_eq!(
            store.settings().read(&SettingKey::new("tx.rollback"))?,
            None,
            "a failed operation must leave no partial write"
        );

        let commit_error: Result<(), PersistenceError> = store.with_transaction(|transaction| {
            transaction.execute_batch(
                "PRAGMA defer_foreign_keys = ON;
                 INSERT INTO recent_databases(profile_id, database_name, recency)
                 VALUES ('missing-profile', 'tenant_a', 1);",
            )?;
            Ok(())
        });
        assert!(
            matches!(commit_error, Err(PersistenceError::OperationFailed(_))),
            "a deferred foreign-key violation must surface at commit"
        );
        assert!(store
            .recent_databases()
            .list(&ConnectionProfileId::new("missing-profile"))?
            .is_empty());
        Ok(())
    }

    #[test]
    fn table_schema_cache_invalidate_database_clears_only_that_database(
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        let schema = columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]);
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_a", "orders", &schema)?;
        store
            .table_schema_cache()
            .write(profile.id(), "tenant_b", "orders", &schema)?;

        store
            .table_schema_cache()
            .invalidate_database(profile.id(), "tenant_a")?;

        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders")?,
            None
        );
        assert_eq!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_b", "orders")?,
            Some(schema),
            "invalidation is scoped to one database"
        );
        Ok(())
    }

    #[test]
    fn usage_kind_storage_mapping_covers_every_variant() {
        let kinds = [
            UsageEventKind::BrowsePage,
            UsageEventKind::TableOpen,
            UsageEventKind::FilterApply,
            UsageEventKind::FilterClear,
            UsageEventKind::SortApply,
            UsageEventKind::SessionProbe,
            UsageEventKind::SessionRestore,
            UsageEventKind::InspectorOpen,
            UsageEventKind::QueryRun,
            UsageEventKind::SessionSummary,
        ];
        for kind in kinds {
            assert_eq!(UsageEventKind::from_storage(kind.as_str()), Some(kind));
        }
        assert_eq!(UsageEventKind::from_storage("tenant_table"), None);

        let mut oversized = UsageEvent::minimal(1_800_000_000, UsageEventKind::BrowsePage);
        oversized.duration_ms = Some(3_600_001);
        assert!(matches!(
            oversized.validate(),
            Err(PersistenceError::InvalidUsageEvent)
        ));
    }

    #[test]
    fn usage_flows_reject_unknown_kind_in_a_corrupt_table() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store.connection().execute_batch(
            "ALTER TABLE usage_events RENAME TO usage_events_checked;
             CREATE TABLE usage_events (recorded_at INTEGER NOT NULL, event_kind TEXT NOT NULL);
             INSERT INTO usage_events VALUES (100, 'unknown_kind');",
        )?;
        assert!(matches!(
            store.usage_events().flow_counts(0),
            Err(PersistenceError::InvalidUsageEvent)
        ));
        Ok(())
    }

    fn assert_operation_failed(
        table: &str,
        operation: impl FnOnce(&mut PersistentStore) -> Result<(), PersistenceError>,
    ) -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store
            .connection()
            .execute_batch(&format!("DROP TABLE {table};"))?;
        let error = operation(&mut store).expect_err("a missing table must fail");
        assert!(
            matches!(error, PersistenceError::OperationFailed(_)),
            "{table} produced unexpected error {error:?}"
        );
        assert!(
            !error.to_string().contains(table),
            "the error must not leak the table name"
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn repositories_redact_failures_when_their_tables_are_missing() -> Result<(), PersistenceError>
    {
        assert_operation_failed("app_settings", |store| {
            store.settings().read(&SettingKey::new("k")).map(|_| ())
        })?;
        assert_operation_failed("app_settings", |store| {
            store
                .settings()
                .write(&SettingKey::new("k"), &SettingValue::new("v"))
        })?;
        assert_operation_failed("app_settings", |store| {
            store.settings().remove(&SettingKey::new("k")).map(|_| ())
        })?;

        assert_operation_failed("credentials", |store| {
            store
                .credentials()
                .read(&CredentialProfileId::new("p"))
                .map(|_| ())
        })?;
        assert_operation_failed("credentials", |store| {
            store
                .credentials()
                .create_or_replace(&stored("c", "p", "pw"))
                .map(|_| ())
        })?;
        assert_operation_failed("credentials", |store| {
            store
                .credentials()
                .update(&stored("c", "p", "pw"))
                .map(|_| ())
        })?;
        assert_operation_failed("credentials", |store| {
            store
                .credentials()
                .delete(&CredentialProfileId::new("p"))
                .map(|_| ())
        })?;

        let profile = recent_profile("p");
        let id = ConnectionProfileId::new("p");
        assert_operation_failed("connection_profiles", |store| {
            store.connection_profiles().list().map(|_| ())
        })?;
        assert_operation_failed("connection_profiles", |store| {
            store.connection_profiles().read(&id).map(|_| ())
        })?;
        assert_operation_failed("connection_profiles", |store| {
            store
                .connection_profiles()
                .save(&profile, &CleartextCredential::new(""))
        })?;
        assert_operation_failed("connection_profiles", |store| {
            store.connection_profiles().delete(&id).map(|_| ())
        })?;

        assert_operation_failed("recent_databases", |store| {
            store.recent_databases().record(&id, "db")
        })?;
        assert_operation_failed("recent_databases", |store| {
            store.recent_databases().list(&id).map(|_| ())
        })?;
        assert_operation_failed("recent_quick_connects", |store| {
            store.recent_quick_connects().record(&id, "db", "orders")
        })?;
        assert_operation_failed("recent_quick_connects", |store| {
            store.recent_quick_connects().list().map(|_| ())
        })?;
        assert_operation_failed("recent_visited_tables", |store| {
            store.recent_visited_tables().record(&id, "db", "orders")
        })?;
        assert_operation_failed("recent_visited_tables", |store| {
            store.recent_visited_tables().list().map(|_| ())
        })?;

        assert_operation_failed("table_browse_preferences", |store| {
            store
                .table_browse_preferences()
                .save(&id, "db", "orders", &[], None)
        })?;
        assert_operation_failed("table_browse_preferences", |store| {
            store
                .table_browse_preferences()
                .load(&id, "db", "orders")
                .map(|_| ())
        })?;
        assert_operation_failed("table_schema_cache", |store| {
            store
                .table_schema_cache()
                .read(&id, "db", "orders")
                .map(|_| ())
        })?;
        assert_operation_failed("table_schema_cache", |store| {
            store.table_schema_cache().write(
                &id,
                "db",
                "orders",
                &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
            )
        })?;
        assert_operation_failed("table_schema_cache", |store| {
            store
                .table_schema_cache()
                .invalidate(&id, "db", "orders")
                .map(|_| ())
        })?;
        assert_operation_failed("table_schema_cache", |store| {
            store.table_schema_cache().invalidate_profile(&id)
        })?;
        assert_operation_failed("table_schema_cache", |store| {
            store.table_schema_cache().invalidate_database(&id, "db")
        })?;
        assert_operation_failed("database_catalog_cache", |store| {
            store.database_catalog_cache().read(&id).map(|_| ())
        })?;
        assert_operation_failed("database_catalog_cache", |store| {
            store
                .database_catalog_cache()
                .write(&id, &names(&["tenant_a"]), false)
        })?;
        assert_operation_failed("database_catalog_cache", |store| {
            store.database_catalog_cache().invalidate(&id).map(|_| ())
        })?;
        assert_operation_failed("database_catalog_cache", |store| {
            store.database_catalog_cache().invalidate_profile(&id)
        })?;
        assert_operation_failed("table_catalog_cache", |store| {
            store.table_catalog_cache().read(&id, "db").map(|_| ())
        })?;
        assert_operation_failed("table_catalog_cache", |store| {
            store
                .table_catalog_cache()
                .write(&id, "db", &names(&["orders"]), false)
        })?;
        assert_operation_failed("table_catalog_cache", |store| {
            store
                .table_catalog_cache()
                .invalidate(&id, "db")
                .map(|_| ())
        })?;
        assert_operation_failed("table_catalog_cache", |store| {
            store.table_catalog_cache().invalidate_profile(&id)
        })?;

        let event = UsageEvent::minimal(1_800_000_000, UsageEventKind::BrowsePage);
        assert_operation_failed("usage_events", |store| {
            store.usage_events().record_batch(&[event]).map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().flow_counts(0).map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().offset_histogram(0).map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store
                .usage_events()
                .cache_hit_rate(UsageEventKind::BrowsePage, 0)
                .map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().recent_events(10).map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().estimated_bytes().map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().row_count().map(|_| ())
        })?;
        assert_operation_failed("usage_events", |store| {
            store.usage_events().enforce_retention(0).map(|_| ())
        })?;

        assert_operation_failed("pinned_tables", |store| {
            store.pinned_tables().add(&id, "db", "orders")
        })?;
        assert_operation_failed("pinned_tables", |store| {
            store
                .pinned_tables()
                .remove(&id, "db", "orders")
                .map(|_| ())
        })?;
        assert_operation_failed("pinned_tables", |store| {
            store.pinned_tables().list(&id, "db").map(|_| ())
        })?;
        assert_operation_failed("saved_snippets", |store| {
            store.saved_snippets().save("s1", "Q", "SELECT 1;")
        })?;
        assert_operation_failed("saved_snippets", |store| {
            store.saved_snippets().delete("s1").map(|_| ())
        })?;
        assert_operation_failed("saved_snippets", |store| {
            store.saved_snippets().list().map(|_| ())
        })?;
        assert_operation_failed("connection_color_tags", |store| {
            store.connection_color_tags().get(&id).map(|_| ())
        })?;
        assert_operation_failed("connection_color_tags", |store| {
            store.connection_color_tags().set(&id, "red")
        })?;
        assert_operation_failed("connection_color_tags", |store| {
            store.connection_color_tags().remove(&id).map(|_| ())
        })?;
        assert_operation_failed("connection_color_tags", |store| {
            store.connection_color_tags().list_all().map(|_| ())
        })?;
        assert_operation_failed("connection_environments", |store| {
            store.connection_environments().get(&id).map(|_| ())
        })?;
        assert_operation_failed("connection_environments", |store| {
            store.connection_environments().set(&id, "dev")
        })?;
        assert_operation_failed("connection_environments", |store| {
            store.connection_environments().remove(&id).map(|_| ())
        })?;
        assert_operation_failed("connection_environments", |store| {
            store.connection_environments().list_all().map(|_| ())
        })?;
        Ok(())
    }

    #[test]
    fn json_readers_cover_escapes_surrogates_and_syntax_failures() {
        assert_eq!(
            decode_string_list(r#"["a\/b","\b\f"]"#).expect("escapes decode"),
            ["a/b", "\u{8}\u{c}"]
        );
        assert_eq!(
            decode_string_list(r#"["\uD834\uDD1E"]"#).expect("surrogate pair decodes"),
            ["\u{1D11E}"]
        );

        for malformed in [
            r#"["ab\"#,
            r#"["\uD834\u0041"]"#,
            r#"["\uDC00"]"#,
            r#"["\u12g4"]"#,
        ] {
            assert!(
                decode_string_list(malformed).is_err(),
                "expected rejection for {malformed:?}"
            );
        }

        assert!(
            parse_table_filters(r#"[{"column":"a","operator":"equal","value":nXLL}]"#).is_err()
        );
        assert!(parse_table_filters(r#"[{"column" "a"}]"#).is_err());
        assert!(parse_table_filters(r#"[{"operator":"equal"}]"#).is_err());
        assert!(parse_table_filters(
            r#"[{"column":"a","operator":"equal","value":null,"bogus":1}]"#
        )
        .is_err());
        assert!(parse_table_filters(r#"[{"column":"a" "operator":"equal"}]"#).is_err());

        assert!(parse_cached_table_stats("").is_err());
        assert!(parse_cached_table_stats(r#"{ "engine" "InnoDB" }"#).is_err());
        assert!(parse_cached_table_stats(r#"{"engine":nXLL}"#).is_err());
        assert!(parse_cached_table_stats(r#"{"engine":"InnoDB","estimated_rows":true}"#).is_err());
        assert!(parse_cached_table_stats(r#"{"engine":"InnoDB","bogus":1}"#).is_err());
        assert!(parse_cached_table_stats(r#"{"engine":"InnoDB" "collation":null}"#).is_err());
        assert!(parse_cached_table_stats(r#"{"engine":"InnoDB"}"#).is_err());

        assert!(parse_cached_table_indexes("").is_err());
        assert!(parse_cached_table_indexes(r#"["not-an-object"]"#).is_err());
        assert!(parse_cached_table_indexes(r#"[{"name" "idx"}]"#).is_err());
        assert!(parse_cached_table_indexes(r#"[{"name":"idx","bogus":1}]"#).is_err());
        assert!(parse_cached_table_indexes(r#"[{"name":"idx" "columns":[]}]"#).is_err());
        assert!(parse_cached_table_indexes(r#"[{"name":"idx"}"#).is_err());
        assert!(parse_cached_table_indexes(
            r#"[{"name":"idx","columns":[],"is_unique":true,"is_primary":false,"index_type":"BTREE","cardinality":null} "x"]"#
        )
        .is_err());

        assert!(parse_cached_columns("").is_err());
        assert!(parse_cached_columns(r#"[{"name" "id"}]"#).is_err());
        assert!(parse_cached_columns(
            r#"[{"name":"id","data_type":"int","nullable":trXe,"column_key":"","is_auto_increment":false}]"#
        )
        .is_err());
        assert!(parse_cached_columns(
            r#"[{"name":"id","data_type":"int","nullable":faXse,"column_key":"","is_auto_increment":false}]"#
        )
        .is_err());
        assert!(parse_cached_columns(
            r#"[{"name":"id","data_type":"int","nullable":true,"column_key":"","is_auto_increment":false,"bogus":1}]"#
        )
        .is_err());
        assert!(parse_cached_columns(
            r#"[{"name":"id","data_type":"int","nullable":true,"column_key":"","is_auto_increment":false} "x"]"#
        )
        .is_err());
    }

    #[test]
    fn catalog_caches_reject_corrupt_and_wrong_typed_rows() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store
            .database_catalog_cache()
            .write(profile.id(), &names(&["tenant_a"]), false)?;
        store
            .table_catalog_cache()
            .write(profile.id(), "tenant_a", &names(&["orders"]), false)?;

        store.connection().execute(
            "UPDATE database_catalog_cache SET databases_json = '[bad'",
            [],
        )?;
        assert!(matches!(
            store.database_catalog_cache().read(profile.id()),
            Err(PersistenceError::InvalidDatabaseCatalogCache)
        ));
        store.connection().execute(
            "UPDATE database_catalog_cache SET databases_json = X'0102', has_more = 1",
            [],
        )?;
        assert!(matches!(
            store.database_catalog_cache().read(profile.id()),
            Err(PersistenceError::OperationFailed(_))
        ));
        store.connection().execute(
            "UPDATE database_catalog_cache SET databases_json = '[]', has_more = 'yes'",
            [],
        )?;
        assert!(matches!(
            store.database_catalog_cache().read(profile.id()),
            Err(PersistenceError::OperationFailed(_))
        ));

        store
            .connection()
            .execute("UPDATE table_catalog_cache SET tables_json = '[bad'", [])?;
        assert!(matches!(
            store.table_catalog_cache().read(profile.id(), "tenant_a"),
            Err(PersistenceError::InvalidTableCatalogCache)
        ));
        store.connection().execute(
            "UPDATE table_catalog_cache SET tables_json = X'0102', has_more = 1",
            [],
        )?;
        assert!(matches!(
            store.table_catalog_cache().read(profile.id(), "tenant_a"),
            Err(PersistenceError::OperationFailed(_))
        ));
        store.connection().execute(
            "UPDATE table_catalog_cache SET tables_json = '[]', has_more = 'yes'",
            [],
        )?;
        assert!(matches!(
            store.table_catalog_cache().read(profile.id(), "tenant_a"),
            Err(PersistenceError::OperationFailed(_))
        ));
        Ok(())
    }

    #[test]
    fn browse_preference_and_schema_cache_reject_wrong_typed_rows() -> Result<(), PersistenceError>
    {
        let mut store = PersistentStore::open_in_memory()?;
        let profile = recent_profile("profile-a");
        store
            .connection_profiles()
            .save(&profile, &CleartextCredential::new(""))?;
        store.table_browse_preferences().save(
            profile.id(),
            "tenant_a",
            "orders",
            &[browse_filter("status", FilterOperator::Equal, Some("open"))],
            Some(&TableSort {
                column: "created_at".to_owned(),
                direction: SortDirection::Ascending,
            }),
        )?;
        store.table_schema_cache().write(
            profile.id(),
            "tenant_a",
            "orders",
            &columns_only_schema(&[cached_column("id", "bigint", false, "PRI", true)]),
        )?;

        store.connection().execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE table_browse_preferences SET sort_direction = NULL;
             PRAGMA ignore_check_constraints = OFF;",
        )?;
        assert!(matches!(
            store
                .table_browse_preferences()
                .load(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::InvalidTableBrowsePreference)
        ));
        store.connection().execute(
            "UPDATE table_browse_preferences SET filters_json = X'0102', sort_column = 'created_at', sort_direction = 'ascending'",
            [],
        )?;
        assert!(matches!(
            store
                .table_browse_preferences()
                .load(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::OperationFailed(_))
        ));

        store
            .connection()
            .execute("UPDATE table_schema_cache SET columns_json = X'0102'", [])?;
        assert!(matches!(
            store
                .table_schema_cache()
                .read(profile.id(), "tenant_a", "orders"),
            Err(PersistenceError::OperationFailed(_))
        ));
        Ok(())
    }

    #[test]
    fn profile_rows_with_unknown_enum_values_are_redacted() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        for (column, value) in [
            ("engine", "oracle"),
            ("access_mode", "admin"),
            ("tls_mode", "maybe"),
        ] {
            store
                .connection()
                .execute_batch("DELETE FROM connection_profiles;")?;
            store.connection().execute(
                "INSERT INTO connection_profiles(
                     profile_id, name, host, port, username, access_mode, tls_mode,
                     default_database, engine, d1_account_id
                 ) VALUES ('p', 'P', 'h', 3306, 'u', 'read_only', 'disabled', NULL, 'mysql', NULL)",
                [],
            )?;
            store.connection().execute_batch(&format!(
                "PRAGMA ignore_check_constraints = ON;
                 UPDATE connection_profiles SET {column} = '{value}';
                 PRAGMA ignore_check_constraints = OFF;"
            ))?;
            assert!(
                matches!(
                    store
                        .connection_profiles()
                        .read(&ConnectionProfileId::new("p")),
                    Err(PersistenceError::OperationFailed(_))
                ),
                "unknown {column} value must not leak"
            );
        }
        Ok(())
    }

    #[test]
    fn usage_event_rows_with_wrong_types_are_redacted() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        store.connection().execute_batch(
            "ALTER TABLE usage_events RENAME TO usage_events_checked;
             CREATE TABLE usage_events (
                 recorded_at INTEGER, event_kind TEXT, offset_bucket INTEGER,
                 page_size INTEGER, filter_count INTEGER, has_explicit_sort INTEGER,
                 refresh INTEGER, cache_hit INTEGER, tab_count INTEGER, duration_ms INTEGER,
                 profile_name TEXT, database_name TEXT, table_name TEXT, sort_column TEXT,
                 sort_indexed INTEGER, limit_value INTEGER, offset_value INTEGER,
                 filter_summary TEXT, sql_text TEXT
             );",
        )?;
        let values = [
            "100",
            "'browse_page'",
            "0",
            "25",
            "0",
            "0",
            "0",
            "0",
            "0",
            "0",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
            "NULL",
        ];
        for bad in 0..values.len() {
            let row: Vec<String> = values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    if index == bad {
                        "X'0102'".to_owned()
                    } else {
                        (*value).to_owned()
                    }
                })
                .collect();
            store.connection().execute(
                &format!("INSERT INTO usage_events VALUES ({})", row.join(", ")),
                [],
            )?;
            assert!(
                matches!(
                    store.usage_events().recent_events(1),
                    Err(PersistenceError::OperationFailed(_))
                ),
                "wrong type in column {bad} must be redacted"
            );
            store.connection().execute("DELETE FROM usage_events", [])?;
        }
        Ok(())
    }

    #[test]
    fn preference_rows_with_wrong_types_are_redacted() -> Result<(), PersistenceError> {
        let mut store = PersistentStore::open_in_memory()?;
        let id = ConnectionProfileId::new("p");
        store
            .connection()
            .execute_batch("PRAGMA foreign_keys = OFF;")?;

        store.connection().execute(
            "INSERT INTO pinned_tables(profile_id, database_name, table_name, position)
             VALUES ('p', 'db', X'0102', 1)",
            [],
        )?;
        assert!(matches!(
            store.pinned_tables().list(&id, "db"),
            Err(PersistenceError::OperationFailed(_))
        ));

        store.connection().execute(
            "INSERT INTO saved_snippets(snippet_id, name, sql, created_at)
             VALUES (X'0102', 'Q', 'SELECT 1;', 1)",
            [],
        )?;
        assert!(matches!(
            store.saved_snippets().list(),
            Err(PersistenceError::OperationFailed(_))
        ));

        store.connection().execute(
            "INSERT INTO connection_color_tags(profile_id, color) VALUES (X'0102', 'red')",
            [],
        )?;
        assert!(matches!(
            store.connection_color_tags().list_all(),
            Err(PersistenceError::OperationFailed(_))
        ));

        store.connection().execute(
            "INSERT INTO connection_environments(profile_id, environment)
             VALUES (X'0102', 'dev')",
            [],
        )?;
        assert!(matches!(
            store.connection_environments().list_all(),
            Err(PersistenceError::OperationFailed(_))
        ));
        Ok(())
    }
}
