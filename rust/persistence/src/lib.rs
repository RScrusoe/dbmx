//! Reusable application-state persistence.

use std::path::Path;
#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt};

use my_dbms_domain::{AccessMode, TlsMode};
use rusqlite::{Connection, Transaction};
use thiserror::Error;

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "persistence";

/// Latest schema owned by this crate.
pub const CURRENT_SCHEMA_VERSION: u32 = 5;
pub const MAX_RECENT_DATABASES_PER_PROFILE: usize = 5;
const MAX_RECENT_DATABASES_PER_PROFILE_SQL: i64 = 5;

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
        let connection = Connection::open(path).map_err(PersistenceError::OpenFailed)?;
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|_| PersistenceError::PermissionFailed)?;
        let mut store = Self { connection };
        store.configure()?;
        store.migrate(APP_MIGRATIONS)?;
        Ok(store)
    }

    fn configure(&self) -> Result<(), PersistenceError> {
        self.connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(PersistenceError::OperationFailed)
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

/// Typed repository demonstrating reuse of the store without a generic ORM.
pub struct SettingsRepository<'a> {
    store: &'a mut PersistentStore,
}

impl SettingsRepository<'_> {
    /// Reads a setting through a prepared statement.
    ///
    /// # Errors
    /// Returns a redacted operation error when the query fails.
    pub fn read(&self, key: &SettingKey) -> Result<Option<SettingValue>, PersistenceError> {
        let mut statement = self
            .store
            .connection
            .prepare("SELECT value FROM app_settings WHERE key = ?1")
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
    host: String,
    port: u16,
    username: String,
    access_mode: AccessMode,
    tls_mode: TlsMode,
    default_database: Option<String>,
}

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
        Self {
            id,
            name: name.into(),
            host: host.into(),
            port,
            username: username.into(),
            access_mode,
            tls_mode,
            default_database,
        }
    }

    #[must_use]
    pub fn id(&self) -> &ConnectionProfileId {
        &self.id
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
}

impl std::fmt::Debug for ConnectionProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConnectionProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .field("default_database", &self.default_database)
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
        let mut statement = self.store.connection.prepare(
            "SELECT profile_id, name, host, port, username, access_mode, tls_mode, default_database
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
        let mut statement = self.store.connection.prepare(
            "SELECT profile_id, name, host, port, username, access_mode, tls_mode, default_database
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
                profile_id, name, host, port, username, access_mode, tls_mode, default_database
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(profile_id) DO UPDATE SET
                name = excluded.name, host = excluded.host, port = excluded.port,
                username = excluded.username, access_mode = excluded.access_mode,
                tls_mode = excluded.tls_mode,
                default_database = excluded.default_database",
                (
                    profile.id.as_str(),
                    profile.name(),
                    profile.host(),
                    i64::from(profile.port()),
                    profile.username(),
                    access_mode_to_storage(profile.access_mode()),
                    tls_mode_to_storage(profile.tls_mode()),
                    profile.default_database(),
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
            .prepare(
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

fn connection_profile_from_row(
    row: &rusqlite::Row<'_>,
) -> Result<ConnectionProfile, rusqlite::Error> {
    let port: u16 = row.get(3)?;
    let access_mode: String = row.get(5)?;
    let tls_mode: String = row.get(6)?;
    Ok(ConnectionProfile::new(
        ConnectionProfileId::new(row.get::<_, String>(0)?),
        row.get::<_, String>(1)?,
        row.get::<_, String>(2)?,
        port,
        row.get::<_, String>(4)?,
        access_mode_from_storage(&access_mode)?,
        tls_mode_from_storage(&tls_mode)?,
        row.get(7)?,
    ))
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
            .prepare(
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
        store.connection().pragma_update(None, "user_version", 9)?;
        assert!(matches!(
            store.migrate(APP_MIGRATIONS),
            Err(PersistenceError::UnsupportedSchema {
                found: 9,
                supported: 5
            })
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
                "connection_profiles",
                "credentials",
                "recent_databases"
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
}
