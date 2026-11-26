//! Synchronous typed FFI adapter. Call these functions only from worker threads.

use crate::profile_editor::ProfileEditorAction;
use my_dbms_ffi::{
    BrowsePageSize, ConnectionProfileInput, ConnectionProfileRecord, ExplorerEngine, ExplorerError,
    KeysetBrowsePageRecord, PrimaryKeyValueInput, RowDeleteInput, TableBrowseInput,
    TableFilterInput, TablePageRecord, TableSortInput,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct FfiSettingsStore {
    engine: Arc<ExplorerEngine>,
}
impl FfiSettingsStore {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }
}
#[derive(Debug)]
pub struct SettingsStoreError;
impl std::fmt::Display for SettingsStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("settings unavailable")
    }
}
impl std::error::Error for SettingsStoreError {}
impl crate::settings::SettingsStore for FfiSettingsStore {
    type Error = SettingsStoreError;
    fn read_app_setting(&self, key: &str) -> Result<Option<String>, Self::Error> {
        self.engine
            .read_app_setting(key.to_owned())
            .map_err(|_| SettingsStoreError)
    }
    fn write_app_setting(&self, key: &str, value: &str) -> Result<(), Self::Error> {
        self.engine
            .write_app_setting(key.to_owned(), value.to_owned())
            .map_err(|_| SettingsStoreError)
    }
    fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
        map_timeout_read(self.engine.read_connect_timeout_secs())
    }
    fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
        map_timeout_read(self.engine.read_query_timeout_secs())
    }
    fn write_connect_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
        self.engine
            .write_connect_timeout_secs(seconds)
            .map_err(|_| SettingsStoreError)
    }
    fn write_query_timeout_secs(&self, seconds: u32) -> Result<(), Self::Error> {
        self.engine
            .write_query_timeout_secs(seconds)
            .map_err(|_| SettingsStoreError)
    }
}

fn map_timeout_read(
    result: Result<Option<u32>, ExplorerError>,
) -> Result<Option<u32>, SettingsStoreError> {
    match result {
        Ok(value) => Ok(value),
        // A corrupt or out-of-range stored value surfaces as an invalid
        // timeout. Cache-style handling of that value (treat it as unset so
        // the caller applies its default) keeps one bad row from aborting the
        // entire settings load; genuine storage failures still propagate.
        Err(ExplorerError::InvalidConnectionTimeout) => Ok(None),
        Err(_) => Err(SettingsStoreError),
    }
}

pub fn save_settings<S: crate::settings::SettingsStore>(
    store: &S,
    settings: &crate::settings::AppSettings,
) -> Result<(), String> {
    settings
        .validate()
        .map_err(|_| "Timeouts must be between 1 and 600 seconds.".to_owned())?;
    let connect = settings
        .connect_timeout_seconds
        .ok_or_else(|| "Connection timeout is missing.".to_owned())?;
    let query = settings
        .query_timeout_seconds
        .ok_or_else(|| "Query timeout is missing.".to_owned())?;
    store
        .write_connect_timeout_secs(connect)
        .map_err(|_| "Connection timeout could not be saved.".to_owned())?;
    store.write_query_timeout_secs(query).map_err(|_| {
        "Connection timeout was saved, but query timeout could not be saved.".to_owned()
    })?;
    crate::settings::save_startup_mode(store, settings.startup_mode)
        .map_err(|_| "Startup setting could not be saved.".to_owned())
}

#[cfg(test)]
mod settings_save_tests {
    use super::*;
    use crate::settings::{AppSettings, SettingsStore};

    #[derive(Debug)]
    struct FakeError;
    impl std::fmt::Display for FakeError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("secret=must-not-escape")
        }
    }
    impl std::error::Error for FakeError {}
    struct FakeStore {
        connect: bool,
        query: bool,
        startup: std::cell::RefCell<Option<String>>,
        fail_startup: bool,
    }
    impl SettingsStore for FakeStore {
        type Error = FakeError;
        fn read_app_setting(&self, key: &str) -> Result<Option<String>, Self::Error> {
            Ok((key == crate::settings::keys::STARTUP_MODE)
                .then(|| self.startup.borrow().clone())
                .flatten())
        }
        fn write_app_setting(&self, key: &str, value: &str) -> Result<(), Self::Error> {
            if key == crate::settings::keys::STARTUP_MODE {
                if self.fail_startup {
                    return Err(FakeError);
                }
                *self.startup.borrow_mut() = Some(value.to_owned());
            }
            Ok(())
        }
        fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(None)
        }
        fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            Ok(None)
        }
        fn write_connect_timeout_secs(&self, _: u32) -> Result<(), Self::Error> {
            if self.connect {
                Ok(())
            } else {
                Err(FakeError)
            }
        }
        fn write_query_timeout_secs(&self, _: u32) -> Result<(), Self::Error> {
            if self.query {
                Ok(())
            } else {
                Err(FakeError)
            }
        }
    }
    #[test]
    fn partial_timeout_save_reports_the_completed_field_without_leaking_store_error() {
        let store = FakeStore {
            connect: true,
            query: false,
            startup: std::cell::RefCell::new(None),
            fail_startup: false,
        };
        let settings = AppSettings {
            connect_timeout_seconds: Some(20),
            query_timeout_seconds: Some(30),
            ..AppSettings::default()
        };
        let error = save_settings(&store, &settings).unwrap_err();
        assert_eq!(
            error,
            "Connection timeout was saved, but query timeout could not be saved."
        );
        assert!(!error.contains("secret"));
    }

    #[test]
    fn startup_choice_roundtrips_for_both_modes_and_reports_store_errors() {
        use crate::settings::{load_settings, StartupMode};
        for mode in [StartupMode::Resume, StartupMode::Fresh] {
            let store = FakeStore {
                connect: true,
                query: true,
                startup: std::cell::RefCell::new(None),
                fail_startup: false,
            };
            let settings = AppSettings {
                startup_mode: mode,
                connect_timeout_seconds: Some(10),
                query_timeout_seconds: Some(60),
                ..AppSettings::default()
            };
            save_settings(&store, &settings).unwrap();
            assert_eq!(load_settings(&store).unwrap().startup_mode, mode);
        }
        let store = FakeStore {
            connect: true,
            query: true,
            startup: std::cell::RefCell::new(None),
            fail_startup: true,
        };
        let settings = AppSettings {
            connect_timeout_seconds: Some(10),
            query_timeout_seconds: Some(60),
            ..AppSettings::default()
        };
        assert_eq!(
            save_settings(&store, &settings).unwrap_err(),
            "Startup setting could not be saved."
        );
    }
}

#[cfg(test)]
mod timeout_read_tests {
    use super::*;
    use crate::settings::{
        load_settings, SettingsStore, DEFAULT_CONNECT_TIMEOUT_SECONDS,
        DEFAULT_QUERY_TIMEOUT_SECONDS,
    };

    fn corrupt_stored_timeout() -> Result<Option<u32>, ExplorerError> {
        Err(ExplorerError::InvalidConnectionTimeout)
    }

    fn storage_failure() -> Result<Option<u32>, ExplorerError> {
        Err(ExplorerError::Persistence)
    }

    fn stored_timeout(seconds: u32) -> Result<Option<u32>, ExplorerError> {
        Ok(Some(seconds))
    }

    struct FfiBackedStore {
        connect: fn() -> Result<Option<u32>, ExplorerError>,
        query: fn() -> Result<Option<u32>, ExplorerError>,
    }

    impl SettingsStore for FfiBackedStore {
        type Error = SettingsStoreError;
        fn read_app_setting(&self, _key: &str) -> Result<Option<String>, Self::Error> {
            Ok(None)
        }
        fn write_app_setting(&self, _key: &str, _value: &str) -> Result<(), Self::Error> {
            Ok(())
        }
        fn read_connect_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            map_timeout_read((self.connect)())
        }
        fn read_query_timeout_secs(&self) -> Result<Option<u32>, Self::Error> {
            map_timeout_read((self.query)())
        }
        fn write_connect_timeout_secs(&self, _seconds: u32) -> Result<(), Self::Error> {
            Ok(())
        }
        fn write_query_timeout_secs(&self, _seconds: u32) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    #[test]
    fn corrupt_stored_timeout_reads_as_none_without_failing_the_load() {
        assert_eq!(map_timeout_read(corrupt_stored_timeout()).unwrap(), None);

        let store = FfiBackedStore {
            connect: corrupt_stored_timeout,
            query: corrupt_stored_timeout,
        };
        let settings = load_settings(&store).expect("corrupt values must not abort settings load");
        assert_eq!(settings.connect_timeout_seconds, None);
        assert_eq!(settings.query_timeout_seconds, None);
        assert_eq!(
            settings.effective_connect_timeout_seconds(),
            DEFAULT_CONNECT_TIMEOUT_SECONDS
        );
        assert_eq!(
            settings.effective_query_timeout_seconds(),
            DEFAULT_QUERY_TIMEOUT_SECONDS
        );
    }

    #[test]
    fn storage_failure_still_propagates_from_either_timeout_read() {
        assert!(map_timeout_read(storage_failure()).is_err());

        let connect_failure = FfiBackedStore {
            connect: storage_failure,
            query: || stored_timeout(30),
        };
        assert!(load_settings(&connect_failure).is_err());

        let query_failure = FfiBackedStore {
            connect: || stored_timeout(20),
            query: storage_failure,
        };
        assert!(load_settings(&query_failure).is_err());
    }

    #[test]
    fn valid_stored_timeouts_are_preserved() {
        assert_eq!(map_timeout_read(stored_timeout(20)).unwrap(), Some(20));

        let store = FfiBackedStore {
            connect: || stored_timeout(20),
            query: || stored_timeout(90),
        };
        let settings = load_settings(&store).unwrap();
        assert_eq!(settings.connect_timeout_seconds, Some(20));
        assert_eq!(settings.query_timeout_seconds, Some(90));
    }
}

#[cfg(test)]
const SESSION_ID: &str = "rune-main";

pub trait ProfileEditorApi: Send + Sync + 'static {
    fn test_draft(&self, input: ConnectionProfileInput) -> Result<(), ProfileActionError>;
    fn test_saved(&self, input: ConnectionProfileInput) -> Result<(), ProfileActionError>;
    fn save(
        &self,
        input: ConnectionProfileInput,
    ) -> Result<ConnectionProfileRecord, ProfileActionError>;
}

/// Redacted classification of a profile-action failure. It keeps just enough
/// of `ExplorerError` for the host to choose distinct, engine-neutral copy
/// without exposing FFI detail at the UI boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileActionErrorKind {
    InvalidProfile,
    SavedPasswordUnavailable,
    ConnectionFailed,
    TimedOut,
    DefaultDatabaseUnverifiable,
    Persistence,
    Initialization,
    InvalidConnectionTimeout,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProfileActionError {
    pub kind: ProfileActionErrorKind,
}

impl ProfileActionError {
    pub fn new(kind: ProfileActionErrorKind) -> Self {
        Self { kind }
    }
}

fn map_profile_action_error(error: ExplorerError) -> ProfileActionError {
    use ProfileActionErrorKind as Kind;
    let kind = match error {
        ExplorerError::InvalidProfile => Kind::InvalidProfile,
        ExplorerError::ProfileNotFound => Kind::SavedPasswordUnavailable,
        ExplorerError::Connection => Kind::ConnectionFailed,
        ExplorerError::OperationTimedOut => Kind::TimedOut,
        ExplorerError::Explorer => Kind::DefaultDatabaseUnverifiable,
        ExplorerError::Persistence => Kind::Persistence,
        ExplorerError::Initialization => Kind::Initialization,
        ExplorerError::InvalidConnectionTimeout => Kind::InvalidConnectionTimeout,
        _ => Kind::Other,
    };
    ProfileActionError::new(kind)
}

pub struct FfiProfileEditorApi {
    engine: Arc<ExplorerEngine>,
}

impl FfiProfileEditorApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }
}

impl ProfileEditorApi for FfiProfileEditorApi {
    fn test_draft(&self, input: ConnectionProfileInput) -> Result<(), ProfileActionError> {
        my_dbms_ffi::test_draft_connection(input).map_err(map_profile_action_error)
    }

    fn test_saved(&self, input: ConnectionProfileInput) -> Result<(), ProfileActionError> {
        self.engine
            .test_connection(input)
            .map_err(map_profile_action_error)
    }

    fn save(
        &self,
        input: ConnectionProfileInput,
    ) -> Result<ConnectionProfileRecord, ProfileActionError> {
        self.engine
            .save_profile(input)
            .map_err(map_profile_action_error)
    }
}

pub enum ProfileEditorResult {
    Tested,
    Saved(ConnectionProfileRecord),
}

#[derive(Clone)]
pub struct BrowsePageRequest {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub sort: Option<TableSortInput>,
    pub offset: u64,
    pub page_size: BrowsePageSize,
    pub filters: Vec<TableFilterInput>,
    pub refresh: bool,
}

#[cfg(test)]
pub trait BrowsePageApi: Send + Sync + 'static {
    fn browse_page(&self, request: BrowsePageRequest) -> Result<TablePageRecord, String>;
}

/// Session-aware engine boundary. Invoke only from worker threads; the engine
/// adapter is synchronous and must never run on Rune's UI thread.
pub trait BrowsePageSessionApi: Send + Sync + 'static {
    fn browse_page_for_session(
        &self,
        session_id: String,
        request: BrowsePageRequest,
    ) -> Result<TablePageRecord, String>;
    /// Rust-only keyset continuation for a sequential "Next". The connector
    /// falls back to OFFSET and reports no cursor for ineligible requests.
    fn browse_keyset_page_for_session(
        &self,
        session_id: String,
        request: BrowsePageRequest,
        cursor: Option<Vec<PrimaryKeyValueInput>>,
    ) -> Result<KeysetBrowsePageRecord, String>;
    fn clear_table_session(&self, session_id: String) -> Result<(), String>;
}

pub struct FfiBrowsePageApi {
    engine: Arc<ExplorerEngine>,
}

impl FfiBrowsePageApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }
}

#[cfg(test)]
impl BrowsePageApi for FfiBrowsePageApi {
    fn browse_page(&self, request: BrowsePageRequest) -> Result<TablePageRecord, String> {
        browse_page_default_session_with(self, request)
    }
}

impl BrowsePageSessionApi for FfiBrowsePageApi {
    fn browse_page_for_session(
        &self,
        session_id: String,
        request: BrowsePageRequest,
    ) -> Result<TablePageRecord, String> {
        browse_page_for_session(self.engine.clone(), session_id, request)
    }

    fn browse_keyset_page_for_session(
        &self,
        session_id: String,
        request: BrowsePageRequest,
        cursor: Option<Vec<PrimaryKeyValueInput>>,
    ) -> Result<KeysetBrowsePageRecord, String> {
        browse_keyset_page_for_session(self.engine.clone(), session_id, request, cursor)
    }

    fn clear_table_session(&self, session_id: String) -> Result<(), String> {
        clear_table_session(self.engine.clone(), session_id)
    }
}

/// Injectable page boundary used by the app worker and synthetic adapter tests.
#[cfg(test)]
pub fn browse_page_with(
    api: &dyn BrowsePageApi,
    request: BrowsePageRequest,
) -> Result<TablePageRecord, String> {
    api.browse_page(request)
}

/// Worker-thread injectable boundary for retained, independent tab sessions.
pub fn browse_page_for_session_with(
    api: &dyn BrowsePageSessionApi,
    session_id: String,
    request: BrowsePageRequest,
) -> Result<TablePageRecord, String> {
    api.browse_page_for_session(session_id, request)
}

/// Worker-thread boundary that selects the OFFSET or keyset route. Keyset is
/// used only for sequential default-order paging; every other navigation keeps
/// the existing OFFSET path and reports no cursor.
pub fn browse_page_for_session_with_mode(
    api: &dyn BrowsePageSessionApi,
    session_id: String,
    request: BrowsePageRequest,
    cursor: Option<Vec<PrimaryKeyValueInput>>,
    keyset: bool,
) -> Result<KeysetBrowsePageRecord, String> {
    if keyset {
        api.browse_keyset_page_for_session(session_id, request, cursor)
    } else {
        browse_page_for_session_with(api, session_id, request).map(|page| KeysetBrowsePageRecord {
            page,
            next_primary_key: None,
        })
    }
}

pub fn clear_table_session_with(
    api: &dyn BrowsePageSessionApi,
    session_id: String,
) -> Result<(), String> {
    api.clear_table_session(session_id)
}

/// Compatibility route for callers that still use the single default session.
#[cfg(test)]
pub fn browse_page_default_session_with(
    api: &dyn BrowsePageSessionApi,
    request: BrowsePageRequest,
) -> Result<TablePageRecord, String> {
    browse_page_for_session_with(api, SESSION_ID.to_owned(), request)
}

/// Executes a profile action through an injectable boundary. Call from a
/// worker thread; no passwords are formatted or logged here.
pub fn profile_editor_action(
    api: &dyn ProfileEditorApi,
    action: ProfileEditorAction,
    input: ConnectionProfileInput,
) -> Result<ProfileEditorResult, ProfileActionError> {
    match action {
        ProfileEditorAction::Test if input.replace_saved_password => {
            api.test_draft(input)?;
            Ok(ProfileEditorResult::Tested)
        }
        ProfileEditorAction::Test => {
            api.test_saved(input)?;
            Ok(ProfileEditorResult::Tested)
        }
        ProfileEditorAction::Save => api.save(input).map(ProfileEditorResult::Saved),
        ProfileEditorAction::Cancel => Err(ProfileActionError::new(ProfileActionErrorKind::Other)),
    }
}

fn default_state_path(home: &Path) -> PathBuf {
    home.join("Library/Application Support/MyDBMS Rune/state.sqlite")
}

fn create_private_state_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .map_err(|_| "app state directory unavailable".to_owned())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|_| "app state directory unavailable".to_owned())
    }
}

pub fn open_default_state() -> Result<
    (
        Arc<ExplorerEngine>,
        Vec<my_dbms_ffi::ConnectionProfileRecord>,
    ),
    String,
> {
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = default_state_path(&base);
    if let Some(parent) = path.parent() {
        create_private_state_dir(parent)?;
    }
    let engine = ExplorerEngine::open(path.to_string_lossy().into_owned())
        .map_err(|error| error.to_string())?;
    let profiles = engine.list_profiles().map_err(|error| error.to_string())?;
    Ok((engine, profiles))
}

pub fn database_catalog(
    engine: Arc<ExplorerEngine>,
    profile_id: String,
) -> Result<Vec<String>, String> {
    engine
        .search_database_catalog(profile_id, None, false)
        .map(|catalog| catalog.databases)
        .map_err(|error| error.to_string())
}

pub fn table_catalog(
    engine: Arc<ExplorerEngine>,
    profile_id: String,
    database: String,
    refresh: bool,
) -> Result<Vec<String>, String> {
    engine
        .table_catalog(profile_id, database, refresh)
        .map(|catalog| catalog.tables)
        .map_err(|error| error.to_string())
}

/// Executes a browse for an explicit retained table session. Call only from a
/// worker thread; do not cross the synchronous FFI boundary on the UI thread.
pub fn browse_page_for_session(
    engine: Arc<ExplorerEngine>,
    session_id: String,
    request: BrowsePageRequest,
) -> Result<TablePageRecord, String> {
    let input = TableBrowseInput {
        offset: request.offset,
        page_size: request.page_size,
        sort: request.sort,
        filters: request.filters,
        default_sort: None,
    };
    engine
        .browse_page_in_session(
            session_id,
            request.profile_id,
            request.database,
            request.table,
            input,
            request.refresh,
            None,
        )
        .map_err(|error| error.to_string())
}

/// Executes a keyset-continuable browse for an explicit retained table session.
/// Call only from a worker thread; do not cross the synchronous FFI boundary on
/// the UI thread.
pub fn browse_keyset_page_for_session(
    engine: Arc<ExplorerEngine>,
    session_id: String,
    request: BrowsePageRequest,
    cursor: Option<Vec<PrimaryKeyValueInput>>,
) -> Result<KeysetBrowsePageRecord, String> {
    let input = TableBrowseInput {
        offset: request.offset,
        page_size: request.page_size,
        sort: request.sort,
        filters: request.filters,
        default_sort: None,
    };
    engine
        .browse_keyset_page_in_session(
            session_id,
            request.profile_id,
            request.database,
            request.table,
            input,
            cursor,
            request.refresh,
            None,
        )
        .map_err(|error| error.to_string())
}

pub fn clear_table_session(engine: Arc<ExplorerEngine>, session_id: String) -> Result<(), String> {
    engine
        .clear_table_session(session_id)
        .map_err(|error| error.to_string())
}

/// Redacted outcome of a row-delete worker call. FFI text is discarded because
/// it can contain SQL, values, or endpoint details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowDeleteError {
    ReadOnly,
    InvalidTarget,
    ApiFailure,
}

impl RowDeleteError {
    pub fn message(self) -> &'static str {
        match self {
            Self::ReadOnly => "Deleting rows is disabled for this read-only connection.",
            Self::InvalidTarget => "These rows cannot be safely targeted by primary key.",
            Self::ApiFailure => {
                "The rows could not be deleted. Refresh the table to check its state, then try again."
            }
        }
    }
}

fn map_row_delete_error(error: ExplorerError) -> RowDeleteError {
    match error {
        ExplorerError::ReadOnly => RowDeleteError::ReadOnly,
        _ => RowDeleteError::ApiFailure,
    }
}

/// Worker-thread boundary for delete preview and execution. Call only off the
/// UI thread; the FFI adapter is synchronous.
pub trait RowDeleteApi: Send + Sync + 'static {
    fn preview_rows(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<Vec<String>, RowDeleteError>;

    fn delete_rows(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<u64, RowDeleteError>;
}

pub struct FfiRowDeleteApi {
    engine: Arc<ExplorerEngine>,
}

impl FfiRowDeleteApi {
    pub fn new(engine: Arc<ExplorerEngine>) -> Self {
        Self { engine }
    }
}

impl RowDeleteApi for FfiRowDeleteApi {
    fn preview_rows(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<Vec<String>, RowDeleteError> {
        self.engine
            .preview_row_delete(session_id, profile_id, database, table, input)
            .map_err(map_row_delete_error)
    }

    fn delete_rows(
        &self,
        session_id: String,
        profile_id: String,
        database: String,
        table: String,
        input: RowDeleteInput,
    ) -> Result<u64, RowDeleteError> {
        self.engine
            .delete_rows(session_id, profile_id, database, table, input)
            .map_err(map_row_delete_error)
    }
}

pub fn preview_row_delete(
    api: &dyn RowDeleteApi,
    session_id: String,
    profile_id: String,
    database: String,
    table: String,
    input: RowDeleteInput,
) -> Result<Vec<String>, RowDeleteError> {
    api.preview_rows(session_id, profile_id, database, table, input)
}

pub fn delete_rows(
    api: &dyn RowDeleteApi,
    session_id: String,
    profile_id: String,
    database: String,
    table: String,
    input: RowDeleteInput,
) -> Result<u64, RowDeleteError> {
    api.delete_rows(session_id, profile_id, database, table, input)
}

#[cfg(test)]
mod profile_action_tests {
    use super::*;
    use my_dbms_ffi::{ProfileAccessMode, ProfileEngine, ProfileTlsMode};
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeProfileApi {
        calls: Mutex<Vec<&'static str>>,
    }

    impl ProfileEditorApi for FakeProfileApi {
        fn test_draft(&self, _input: ConnectionProfileInput) -> Result<(), ProfileActionError> {
            self.calls.lock().unwrap().push("draft-test");
            Ok(())
        }

        fn test_saved(&self, _input: ConnectionProfileInput) -> Result<(), ProfileActionError> {
            self.calls.lock().unwrap().push("saved-test");
            Ok(())
        }

        fn save(
            &self,
            input: ConnectionProfileInput,
        ) -> Result<ConnectionProfileRecord, ProfileActionError> {
            self.calls.lock().unwrap().push("save");
            Ok(ConnectionProfileRecord {
                id: input.id,
                name: input.name,
                host: input.host,
                port: input.port,
                username: input.username,
                access_mode: input.access_mode,
                tls_mode: input.tls_mode,
                default_database: input.default_database,
                folder: input.folder,
                engine: input.engine,
                d1_account_id: input.d1_account_id,
            })
        }
    }

    fn input(replace_saved_password: bool) -> ConnectionProfileInput {
        ConnectionProfileInput {
            id: "synthetic-profile".into(),
            name: "Synthetic profile".into(),
            host: "db.example.test".into(),
            port: 3306,
            username: "fixture".into(),
            password: String::new(),
            replace_saved_password,
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Preferred,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    #[test]
    fn profile_actions_route_draft_test_saved_credential_test_and_save() {
        let api = FakeProfileApi::default();
        assert!(matches!(
            profile_editor_action(&api, ProfileEditorAction::Test, input(true)),
            Ok(ProfileEditorResult::Tested)
        ));
        assert!(matches!(
            profile_editor_action(&api, ProfileEditorAction::Test, input(false)),
            Ok(ProfileEditorResult::Tested)
        ));
        let saved = profile_editor_action(&api, ProfileEditorAction::Save, input(false)).unwrap();
        assert!(matches!(saved, ProfileEditorResult::Saved(_)));
        assert_eq!(
            *api.calls.lock().unwrap(),
            ["draft-test", "saved-test", "save"]
        );
    }
}

#[cfg(test)]
mod profile_action_error_tests {
    use super::*;

    #[test]
    fn explorer_error_kinds_are_preserved_for_distinct_host_copy() {
        use ProfileActionErrorKind as Kind;
        let cases = [
            (ExplorerError::OperationTimedOut, Kind::TimedOut),
            (ExplorerError::Connection, Kind::ConnectionFailed),
            (ExplorerError::Explorer, Kind::DefaultDatabaseUnverifiable),
            (
                ExplorerError::ProfileNotFound,
                Kind::SavedPasswordUnavailable,
            ),
            (ExplorerError::InvalidProfile, Kind::InvalidProfile),
            (ExplorerError::Persistence, Kind::Persistence),
            (ExplorerError::Initialization, Kind::Initialization),
            (
                ExplorerError::InvalidConnectionTimeout,
                Kind::InvalidConnectionTimeout,
            ),
            (ExplorerError::ReadOnly, Kind::Other),
        ];
        for (error, expected) in cases {
            let label = format!("{error:?}");
            assert_eq!(map_profile_action_error(error).kind, expected, "{label}");
        }
    }

    #[test]
    fn timeout_and_connection_failure_keep_distinct_kinds() {
        assert_ne!(
            map_profile_action_error(ExplorerError::OperationTimedOut).kind,
            map_profile_action_error(ExplorerError::Connection).kind
        );
    }
}

#[cfg(test)]
mod browse_page_api_tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingSessionApi {
        sessions: Mutex<Vec<String>>,
        routes: Mutex<Vec<&'static str>>,
        cursors: Mutex<Vec<Option<Vec<PrimaryKeyValueInput>>>>,
        retained: Mutex<HashSet<String>>,
        database_fetches: Mutex<usize>,
        retained_hits: Mutex<usize>,
    }

    impl BrowsePageSessionApi for RecordingSessionApi {
        fn browse_page_for_session(
            &self,
            session_id: String,
            request: BrowsePageRequest,
        ) -> Result<TablePageRecord, String> {
            self.sessions.lock().unwrap().push(session_id.clone());
            self.routes.lock().unwrap().push("offset");
            self.cursors.lock().unwrap().push(None);
            let key = format!(
                "{session_id}|{}|{}|{}|{:?}|{:?}",
                request.profile_id,
                request.database,
                request.table,
                request.offset,
                request.filters
            );
            let mut retained = self.retained.lock().unwrap();
            if request.refresh || !retained.contains(&key) {
                *self.database_fetches.lock().unwrap() += 1;
                retained.insert(key);
            } else {
                *self.retained_hits.lock().unwrap() += 1;
            }
            Err("synthetic page omitted".into())
        }

        fn browse_keyset_page_for_session(
            &self,
            session_id: String,
            request: BrowsePageRequest,
            cursor: Option<Vec<PrimaryKeyValueInput>>,
        ) -> Result<KeysetBrowsePageRecord, String> {
            self.sessions.lock().unwrap().push(session_id.clone());
            self.routes.lock().unwrap().push("keyset");
            self.cursors.lock().unwrap().push(cursor);
            let key = format!(
                "{session_id}|{}|{}|{}|{:?}|{:?}",
                request.profile_id,
                request.database,
                request.table,
                request.offset,
                request.filters
            );
            let mut retained = self.retained.lock().unwrap();
            if request.refresh || !retained.contains(&key) {
                *self.database_fetches.lock().unwrap() += 1;
                retained.insert(key);
            } else {
                *self.retained_hits.lock().unwrap() += 1;
            }
            Err("synthetic keyset page omitted".into())
        }

        fn clear_table_session(&self, session_id: String) -> Result<(), String> {
            self.sessions
                .lock()
                .unwrap()
                .push(format!("clear:{session_id}"));
            self.retained
                .lock()
                .unwrap()
                .retain(|key| !key.starts_with(&format!("{session_id}|")));
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeBrowsePageApi {
        cached: Mutex<HashSet<String>>,
        fetch_count: Mutex<usize>,
    }

    impl BrowsePageApi for FakeBrowsePageApi {
        fn browse_page(&self, request: BrowsePageRequest) -> Result<TablePageRecord, String> {
            let cache_key = format!(
                "{}|{}|{}|{}|{:?}|{:?}|{:?}",
                request.profile_id,
                request.database,
                request.table,
                request.offset,
                request.page_size,
                request.sort,
                request.filters
            );
            let mut cached = self.cached.lock().unwrap();
            if request.refresh || !cached.contains(&cache_key) {
                *self.fetch_count.lock().unwrap() += 1;
                cached.insert(cache_key);
            }
            Err("synthetic page omitted".into())
        }
    }

    fn request(table: &str, refresh: bool) -> BrowsePageRequest {
        BrowsePageRequest {
            profile_id: "synthetic-profile".into(),
            database: "synthetic-database".into(),
            table: table.into(),
            sort: None,
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            refresh,
        }
    }

    #[test]
    fn injected_page_adapter_reuses_revisited_table_and_refresh_bypasses_cache() {
        let api = FakeBrowsePageApi::default();
        assert!(browse_page_with(&api, request("events", false)).is_err());
        assert!(browse_page_with(&api, request("accounts", false)).is_err());
        assert!(browse_page_with(&api, request("events", false)).is_err());
        assert_eq!(*api.fetch_count.lock().unwrap(), 2);

        assert!(browse_page_with(&api, request("events", true)).is_err());
        assert_eq!(*api.fetch_count.lock().unwrap(), 3);
    }

    #[test]
    fn explicit_session_is_forwarded_and_default_wrapper_keeps_legacy_session() {
        let api = RecordingSessionApi::default();
        assert!(
            browse_page_for_session_with(&api, "tab-42".into(), request("events", false)).is_err()
        );
        assert!(browse_page_default_session_with(&api, request("events", false)).is_err());
        assert_eq!(*api.sessions.lock().unwrap(), ["tab-42", "rune-main"]);
    }

    #[test]
    fn tab_browse_sessions_retain_a_b_a_and_refresh_only_the_requested_session() {
        let api = RecordingSessionApi::default();
        let mut request = request("events", false);
        for session in ["tab-a", "tab-b", "tab-a"] {
            assert!(browse_page_for_session_with(&api, session.into(), request.clone()).is_err());
        }
        assert_eq!(*api.database_fetches.lock().unwrap(), 2);
        assert_eq!(*api.retained_hits.lock().unwrap(), 1);

        request.refresh = true;
        assert!(browse_page_for_session_with(&api, "tab-a".into(), request.clone()).is_err());
        assert_eq!(*api.database_fetches.lock().unwrap(), 3);
        assert_eq!(
            *api.sessions.lock().unwrap(),
            ["tab-a", "tab-b", "tab-a", "tab-a"]
        );

        request.refresh = false;
        clear_table_session_with(&api, "tab-b".into()).unwrap();
        assert!(browse_page_for_session_with(&api, "tab-a".into(), request.clone()).is_err());
        assert!(browse_page_for_session_with(&api, "tab-b".into(), request).is_err());
        assert_eq!(*api.database_fetches.lock().unwrap(), 4);
        let sessions = api.sessions.lock().unwrap();
        assert!(sessions.iter().any(|session| session == "clear:tab-b"));
        assert!(sessions.iter().any(|session| session == "tab-a"));
    }

    fn cursor(id: &str) -> Vec<PrimaryKeyValueInput> {
        vec![PrimaryKeyValueInput {
            column: "id".into(),
            value: id.into(),
        }]
    }

    #[test]
    fn keyset_mode_routes_to_keyset_and_carries_the_cursor() {
        let api = RecordingSessionApi::default();
        let result = browse_page_for_session_with_mode(
            &api,
            "tab-1".into(),
            request("events", false),
            Some(cursor("42")),
            true,
        );
        assert!(result.is_err());
        assert_eq!(*api.routes.lock().unwrap(), ["keyset"]);
        assert_eq!(*api.cursors.lock().unwrap(), [Some(cursor("42"))]);
    }

    #[test]
    fn offset_mode_routes_to_offset_and_drops_the_cursor() {
        let api = RecordingSessionApi::default();
        let mut req = request("events", false);
        req.sort = Some(TableSortInput {
            column: "name".into(),
            direction: my_dbms_ffi::TableSortDirection::Ascending,
        });
        let result =
            browse_page_for_session_with_mode(&api, "tab-1".into(), req, Some(cursor("42")), false);
        assert!(result.is_err());
        assert_eq!(*api.routes.lock().unwrap(), ["offset"]);
        assert_eq!(*api.cursors.lock().unwrap(), [None]);
    }

    #[test]
    fn keyset_mode_reuses_revisited_table_and_refresh_bypasses_cache() {
        let api = RecordingSessionApi::default();
        let req = request("events", false);
        for cursor_value in [Some(cursor("42")), None] {
            let _ = browse_page_for_session_with_mode(
                &api,
                "tab-1".into(),
                req.clone(),
                cursor_value,
                true,
            );
        }
        assert_eq!(*api.database_fetches.lock().unwrap(), 1);
        assert_eq!(*api.retained_hits.lock().unwrap(), 1);

        let mut refresh = request("events", true);
        refresh.sort = None;
        let _ = browse_page_for_session_with_mode(
            &api,
            "tab-1".into(),
            refresh,
            Some(cursor("42")),
            true,
        );
        assert_eq!(*api.database_fetches.lock().unwrap(), 2);
    }

    #[test]
    fn real_ffi_adapter_reuses_and_clears_tab_sessions() {
        use my_dbms_ffi::{ProfileAccessMode, ProfileEngine, ProfileTlsMode};
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        const CHILD: &str = "MYDBMS_CACHE_ADAPTER_TEST_HOME";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let engine =
                ExplorerEngine::open(root.join("state.sqlite").to_string_lossy().into_owned())
                    .expect("temporary engine opens");
            engine
                .save_profile(ConnectionProfileInput {
                    id: "synthetic-profile".into(),
                    name: "Fixture".into(),
                    host: String::new(),
                    port: 0,
                    username: String::new(),
                    password: String::new(),
                    replace_saved_password: true,
                    access_mode: ProfileAccessMode::ReadOnly,
                    tls_mode: ProfileTlsMode::Preferred,
                    default_database: Some("synthetic-database".into()),
                    folder: None,
                    engine: ProfileEngine::D1,
                    d1_account_id: None,
                })
                .expect("fixture profile saves");
            let api = FfiBrowsePageApi::new(engine);
            let count = || {
                fs::read_to_string(root.join("selects"))
                    .unwrap_or_default()
                    .lines()
                    .count()
            };
            let browse = |session: &str, refresh| {
                browse_page_for_session_with(&api, session.into(), request("events", refresh))
                    .expect("fixture page loads")
            };
            let a = browse("tab-a", false);
            let b = browse("tab-b", false);
            assert_eq!((a.row_count, b.row_count, count()), (1, 1, 2));
            assert_eq!(a.column_chunks[0].int64_values, [7]);
            let revisit = browse("tab-a", false);
            assert_eq!(revisit.column_chunks, a.column_chunks);
            assert_eq!(count(), 2, "A revisit must not fetch");
            let refreshed = browse("tab-a", true);
            assert_eq!(refreshed.row_count, 1);
            assert_eq!(count(), 3, "explicit refresh fetches");
            clear_table_session_with(&api, "tab-b".into()).expect("session clears");
            browse("tab-a", false);
            assert_eq!(count(), 3, "clearing B preserves A");
            browse("tab-b", false);
            assert_eq!(count(), 4, "cleared B fetches again");
            return;
        }

        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Scratch(std::env::temp_dir().join(format!(
            "mydbms-rune-cache-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )));
        let bin = root.0.join(".bun/bin");
        fs::create_dir_all(&bin).unwrap();
        let wrangler = bin.join("wrangler");
        fs::write(&wrangler, r##"#!/bin/sh
previous=; sql=
for arg in "$@"; do
  if [ "$previous" = --command ]; then sql="$arg"; fi
  previous="$arg"
done
case "$sql" in
  *pragma_table_info*) printf '%s' '[{"success":true,"results":[{"name":"id","type":"INTEGER","not_null":1,"pk":1}]}]' ;;
  SELECT*) printf 'fetch\n' >> "$HOME/selects"; printf '%s' '[{"success":true,"results":[{"id":7}]}]' ;;
  *) exit 1 ;;
esac
"##).unwrap();
        fs::set_permissions(&wrangler, fs::Permissions::from_mode(0o755)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "engine::browse_page_api_tests::real_ffi_adapter_reuses_and_clears_tab_sessions",
                "--nocapture",
            ])
            .env("HOME", &root.0)
            .env(CHILD, &root.0)
            .output()
            .expect("isolated test starts");
        assert!(
            output.status.success(),
            "isolated test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated child must run the test"
        );
    }
}

#[cfg(test)]
mod default_state_path_tests {
    use super::*;

    #[test]
    fn rune_state_is_separate_from_swift_state() {
        let home = Path::new("/synthetic home");
        assert_eq!(
            default_state_path(home),
            home.join("Library/Application Support/MyDBMS Rune/state.sqlite")
        );
        assert_ne!(
            default_state_path(home),
            home.join("Library/Application Support/MyDBMS/state.sqlite")
        );
    }
}

#[cfg(test)]
mod row_delete_api_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct FakeRowDeleteApi {
        preview_result: Result<Vec<String>, RowDeleteError>,
        delete_result: Result<u64, RowDeleteError>,
        preview_calls: AtomicU64,
        delete_calls: AtomicU64,
    }

    impl RowDeleteApi for FakeRowDeleteApi {
        fn preview_rows(
            &self,
            _session_id: String,
            _profile_id: String,
            _database: String,
            _table: String,
            _input: RowDeleteInput,
        ) -> Result<Vec<String>, RowDeleteError> {
            self.preview_calls.fetch_add(1, Ordering::Relaxed);
            self.preview_result.clone()
        }

        fn delete_rows(
            &self,
            _session_id: String,
            _profile_id: String,
            _database: String,
            _table: String,
            _input: RowDeleteInput,
        ) -> Result<u64, RowDeleteError> {
            self.delete_calls.fetch_add(1, Ordering::Relaxed);
            self.delete_result.clone()
        }
    }

    fn input() -> RowDeleteInput {
        RowDeleteInput { rows: Vec::new() }
    }

    #[test]
    fn row_delete_worker_boundary_forwards_exact_calls() {
        let api = FakeRowDeleteApi {
            preview_result: Ok(vec!["DELETE FROM `t` WHERE `id` = 1".into()]),
            delete_result: Ok(1),
            preview_calls: AtomicU64::new(0),
            delete_calls: AtomicU64::new(0),
        };
        assert_eq!(
            preview_row_delete(
                &api,
                "session".into(),
                "profile".into(),
                "database".into(),
                "t".into(),
                input(),
            ),
            Ok(vec!["DELETE FROM `t` WHERE `id` = 1".into()])
        );
        assert_eq!(
            delete_rows(
                &api,
                "session".into(),
                "profile".into(),
                "database".into(),
                "t".into(),
                input(),
            ),
            Ok(1)
        );
        assert_eq!(api.preview_calls.load(Ordering::Relaxed), 1);
        assert_eq!(api.delete_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn row_delete_errors_are_redacted_and_read_only_is_distinct() {
        assert_eq!(
            RowDeleteError::ReadOnly.message(),
            "Deleting rows is disabled for this read-only connection."
        );
        assert_eq!(
            RowDeleteError::ApiFailure.message(),
            "The rows could not be deleted. Refresh the table to check its state, then try again."
        );
        assert_eq!(
            RowDeleteError::InvalidTarget.message(),
            "These rows cannot be safely targeted by primary key."
        );
        assert!(!RowDeleteError::ApiFailure.message().contains("secret"));
        assert_eq!(
            map_row_delete_error(ExplorerError::ReadOnly),
            RowDeleteError::ReadOnly
        );
        assert_eq!(
            map_row_delete_error(ExplorerError::Connection),
            RowDeleteError::ApiFailure
        );
    }
}

#[cfg(test)]
mod ffi_boundary_tests {
    use super::*;
    use crate::settings::SettingsStore;
    use my_dbms_ffi::{BrowsePageSize, ProfileAccessMode, ProfileEngine, ProfileTlsMode};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scratch_engine() -> (Scratch, Arc<ExplorerEngine>) {
        let dir = Scratch(std::env::temp_dir().join(format!(
            "mydbms-rune-ffi-errors-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        fs::create_dir_all(&dir.0).unwrap();
        let engine =
            ExplorerEngine::open(dir.0.join("state.sqlite").to_string_lossy().into_owned())
                .expect("local application state opens");
        (dir, engine)
    }

    fn profile_input() -> ConnectionProfileInput {
        ConnectionProfileInput {
            id: "missing-profile".into(),
            name: "Missing".into(),
            host: String::new(),
            port: 0,
            username: String::new(),
            password: String::new(),
            replace_saved_password: false,
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Preferred,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    fn browse_request() -> BrowsePageRequest {
        BrowsePageRequest {
            profile_id: "missing-profile".into(),
            database: "missing-database".into(),
            table: "missing_table".into(),
            sort: None,
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            refresh: false,
        }
    }

    #[test]
    fn settings_adapter_roundtrips_typed_values_through_local_state() {
        let (_dir, engine) = scratch_engine();
        let store = FfiSettingsStore::new(engine);
        assert!(store.read_app_setting("missing.key").unwrap().is_none());
        store.write_app_setting("rune.test.key", "value").unwrap();
        assert_eq!(
            store.read_app_setting("rune.test.key").unwrap().as_deref(),
            Some("value")
        );
        store.write_connect_timeout_secs(20).unwrap();
        store.write_query_timeout_secs(90).unwrap();
        assert_eq!(store.read_connect_timeout_secs().unwrap(), Some(20));
        assert_eq!(store.read_query_timeout_secs().unwrap(), Some(90));
    }

    #[test]
    fn missing_profile_is_a_redacted_error_at_every_ffi_boundary() {
        let (_dir, engine) = scratch_engine();
        let editor = FfiProfileEditorApi::new(engine.clone());
        assert!(editor.test_saved(profile_input()).is_err());
        assert!(editor.save(profile_input()).is_err());

        let browsing = FfiBrowsePageApi::new(engine.clone());
        assert!(browse_page_for_session_with(&browsing, "tab-1".into(), browse_request()).is_err());
        assert!(browse_page_for_session_with_mode(
            &browsing,
            "tab-1".into(),
            browse_request(),
            None,
            true
        )
        .is_err());
        let _ = clear_table_session_with(&browsing, "tab-1".into());
        assert!(database_catalog(engine.clone(), "missing-profile".into()).is_err());
        assert!(table_catalog(
            engine.clone(),
            "missing-profile".into(),
            "missing-database".into(),
            false
        )
        .is_err());
        assert!(browse_page_for_session(engine.clone(), "tab-1".into(), browse_request()).is_err());
        assert!(browse_keyset_page_for_session(
            engine.clone(),
            "tab-1".into(),
            browse_request(),
            None
        )
        .is_err());

        let deleting = FfiRowDeleteApi::new(engine);
        assert!(preview_row_delete(
            &deleting,
            "tab-1".into(),
            "missing-profile".into(),
            "missing-database".into(),
            "missing_table".into(),
            RowDeleteInput { rows: Vec::new() }
        )
        .is_err());
        assert!(delete_rows(
            &deleting,
            "tab-1".into(),
            "missing-profile".into(),
            "missing-database".into(),
            "missing_table".into(),
            RowDeleteInput { rows: Vec::new() }
        )
        .is_err());
    }

    #[test]
    fn private_state_directory_is_created_with_owner_only_permissions() {
        let dir = Scratch(std::env::temp_dir().join(format!(
            "mydbms-rune-state-dir-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        let nested = dir.0.join("Library/Application Support/MyDBMS Rune");
        create_private_state_dir(&nested).unwrap();
        assert!(nested.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let blocked = dir.0.join("blocked");
        fs::write(&blocked, "not a directory").unwrap();
        assert!(create_private_state_dir(&blocked.join("child")).is_err());
    }

    #[test]
    fn save_settings_rejects_invalid_and_missing_timeouts_before_writing() {
        use crate::settings::{load_settings, AppSettings};
        let (_dir, engine) = scratch_engine();
        let store = FfiSettingsStore::new(engine);
        let invalid = AppSettings {
            connect_timeout_seconds: Some(0),
            query_timeout_seconds: Some(30),
            ..AppSettings::default()
        };
        assert_eq!(
            save_settings(&store, &invalid).unwrap_err(),
            "Timeouts must be between 1 and 600 seconds."
        );
        let missing_connect = AppSettings {
            connect_timeout_seconds: None,
            query_timeout_seconds: Some(30),
            ..AppSettings::default()
        };
        assert_eq!(
            save_settings(&store, &missing_connect).unwrap_err(),
            "Connection timeout is missing."
        );
        let missing_query = AppSettings {
            connect_timeout_seconds: Some(20),
            query_timeout_seconds: None,
            ..AppSettings::default()
        };
        assert_eq!(
            save_settings(&store, &missing_query).unwrap_err(),
            "Query timeout is missing."
        );
        assert!(load_settings(&store)
            .unwrap()
            .connect_timeout_seconds
            .is_none());
    }
}
