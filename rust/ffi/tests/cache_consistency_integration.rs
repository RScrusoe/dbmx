//! Cache-consistency integration suite against a live `MySQL` 8 container.
//!
//! Focus: agreement between the in-process `ExplorerEngine` session cache, the
//! durable `SQLite` state stores (schema cache, database/table catalog caches,
//! settings, recents), and what a fresh engine process observes after a
//! simulated relaunch (`ExplorerEngine::open` on the same state path).
//!
//! Run through the harness (`./scripts/test-integration.sh --keep` or with the
//! `MYSQL_TEST_*` environment contract exported):
//! ```text
//! cargo test -p my-dbms-ffi --test cache_consistency_integration -- --ignored
//! ```
//!
//! Engine methods block on the engine's internal tokio runtime, so tests stay
//! plain `#[test]` fns and wrap only direct connector calls in a dedicated
//! test-local runtime. Structural DDL for schema/catalog-mutation tests goes
//! through the container CLI; ad-hoc DML/DDL additionally runs through the
//! engine on read-write profiles (F-045), confined to a scratch database so
//! it never touches shared fixtures.
//!
//! Fixture writes are limited to `created_ts.label` (via `id`) and
//! `mydbms_it_extra.lonely.note` (via `id`); every mutation restores its seed
//! value via a panic-safe guard. Tests that touch shared fixture rows or run
//! DDL serialize on a process-wide lock so parallel test threads stay
//! order-independent.

#![allow(clippy::too_many_lines)]

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use my_dbms_connectors::{ConnectorError, DatabaseExplorer, MySqlExplorer};
use my_dbms_domain::{AccessMode, CellUpdateRequest, ConnectionConfig, PrimaryKeyValue, TlsMode};
use my_dbms_ffi::{
    BrowsePageSize, CellUpdateInput, ColumnKind, ConnectionProfileInput, DiagnosticsEventOutcome,
    ExplorerEngine, ExplorerError, PrimaryKeyValueInput, ProfileAccessMode, ProfileEngine,
    ProfileTlsMode, QueryInput, SchemaFindingSeverity, TableBrowseInput, TableFilterInput,
    TableFilterOperator, TablePageRecord, TableSortDirection, TableSortInput,
};
use my_dbms_persistence::{ConnectionProfileId, PersistentStore};

const CONTAINER_NAME: &str = "mydbms-it-mysql";
const EXTRA_DATABASE: &str = "mydbms_it_extra";
/// Scratch database for the read-write guard test. DDL/DML stays out of the
/// shared fixtures so parallel tests keep their exact table lists, and the
/// name avoids the `dbms_it` fragment catalog tests filter on.
const PROBE_DB: &str = "mydbms_write_probe";
/// FFI-side bound (private const in the boundary crate) pinned here so a
/// silent limit change surfaces as a failing contract test.
const MAX_APP_SETTING_VALUE_BYTES: usize = 64 * 1024;

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

struct MysqlEnv {
    host: String,
    port: u16,
    username: String,
    password: String,
    database: String,
}

fn env_var(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} must be set by scripts/test-integration.sh"))
}

fn mysql_env() -> MysqlEnv {
    MysqlEnv {
        host: env_var("MYSQL_TEST_HOST"),
        port: env_var("MYSQL_TEST_PORT").parse().expect("port parses"),
        username: env_var("MYSQL_TEST_USERNAME"),
        password: env_var("MYSQL_TEST_PASSWORD"),
        database: env_var("MYSQL_TEST_DATABASE"),
    }
}

fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .expect("test runtime builds")
}

fn open_engine(state_path: &str) -> Arc<ExplorerEngine> {
    ExplorerEngine::open(state_path.to_owned()).expect("engine opens")
}

fn state_dir() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().expect("temporary state directory");
    let path = directory
        .path()
        .join("state.sqlite")
        .to_string_lossy()
        .into_owned();
    (directory, path)
}

static FIXTURE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_fixture_writes() -> MutexGuard<'static, ()> {
    FIXTURE_WRITE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn mutation_config(env: &MysqlEnv) -> ConnectionConfig {
    ConnectionConfig {
        host: env.host.clone(),
        port: env.port,
        username: env.username.clone(),
        password: env.password.clone(),
        access_mode: AccessMode::ReadWrite,
        tls_mode: TlsMode::Disabled,
        connect_timeout_secs: None,
        query_timeout_secs: None,
    }
}

fn connect_mutation_explorer(runtime: &tokio::runtime::Runtime, env: &MysqlEnv) -> MySqlExplorer {
    runtime
        .block_on(MySqlExplorer::connect(&mutation_config(env)))
        .expect("mutation explorer connects")
}

fn profile_input(
    env: &MysqlEnv,
    id: &str,
    database: Option<&str>,
    access_mode: ProfileAccessMode,
) -> ConnectionProfileInput {
    ConnectionProfileInput {
        id: id.to_owned(),
        name: format!("IT {id}"),
        host: env.host.clone(),
        port: env.port,
        username: env.username.clone(),
        password: env.password.clone(),
        replace_saved_password: true,
        access_mode,
        tls_mode: ProfileTlsMode::Disabled,
        default_database: database.map(ToOwned::to_owned),
        folder: None,
        engine: ProfileEngine::MySql,
        d1_account_id: None,
    }
}

fn browse_input(offset: u64) -> TableBrowseInput {
    TableBrowseInput {
        offset,
        page_size: BrowsePageSize::TwentyFive,
        sort: None,
        filters: Vec::new(),
        default_sort: None,
    }
}

fn cell_update(
    target_column: &str,
    pk_column: &str,
    pk_value: i64,
    new_value: Option<String>,
) -> CellUpdateInput {
    CellUpdateInput {
        target_column: target_column.to_owned(),
        primary_key_values: vec![PrimaryKeyValueInput {
            column: pk_column.to_owned(),
            value: pk_value.to_string(),
        }],
        new_value,
    }
}

fn label_update(id: i64, new_value: &str) -> CellUpdateInput {
    cell_update("label", "id", id, Some(new_value.to_owned()))
}

fn mutate_label_via_connector(
    runtime: &tokio::runtime::Runtime,
    explorer: &MySqlExplorer,
    database: &str,
    id: i64,
    new_value: &str,
) {
    let request = CellUpdateRequest {
        target_column: "label".to_owned(),
        primary_key_values: vec![PrimaryKeyValue {
            column: "id".to_owned(),
            value: id.to_string(),
        }],
        new_value: Some(new_value.to_owned()),
    };
    runtime
        .block_on(explorer.update_cell(database, "created_ts", &request))
        .expect("connector label update succeeds");
}

/// Runs one batch of statements against the container CLI. Used only for DDL,
/// which neither the engine nor the connector exposes by design.
fn mysql_ddl(admin_password: &str, statements: &[String]) {
    let output = std::process::Command::new("docker")
        .args([
            "exec",
            CONTAINER_NAME,
            "mysql",
            "-uroot",
            &format!("--password={admin_password}"),
            "-e",
            &statements.join("; "),
        ])
        .output()
        .expect("docker CLI runs");
    assert!(
        output.status.success(),
        "DDL {statements:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct AddedColumn {
    admin_password: String,
    drop_statement: String,
    armed: bool,
}

impl AddedColumn {
    fn arm(env: &MysqlEnv, database: &str, table: &str, column: &str) -> Self {
        mysql_ddl(
            &env.password,
            &[format!(
                "ALTER TABLE `{database}`.`{table}` ADD COLUMN `{column}` VARCHAR(10) NULL"
            )],
        );
        Self {
            admin_password: env.password.clone(),
            drop_statement: format!("ALTER TABLE `{database}`.`{table}` DROP COLUMN `{column}`"),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AddedColumn {
    fn drop(&mut self) {
        if self.armed {
            mysql_ddl(
                &self.admin_password,
                std::slice::from_ref(&self.drop_statement),
            );
        }
    }
}

struct ScratchDatabase {
    admin_password: String,
    name: String,
    armed: bool,
}

impl ScratchDatabase {
    fn create(env: &MysqlEnv, name: &str) -> Self {
        mysql_ddl(&env.password, &[format!("CREATE DATABASE `{name}`")]);
        Self {
            admin_password: env.password.clone(),
            name: name.to_owned(),
            armed: true,
        }
    }
}

impl Drop for ScratchDatabase {
    fn drop(&mut self) {
        if self.armed {
            mysql_ddl(
                &self.admin_password,
                &[format!("DROP DATABASE IF EXISTS `{}`", self.name)],
            );
        }
    }
}

/// Restores one mutated cell to its seed value on scope exit, including panic
/// unwinding. The next harness seed run repairs any residual failure.
struct CellRestore {
    config: ConnectionConfig,
    database: String,
    table: &'static str,
    request: CellUpdateRequest,
    restored: bool,
}

impl CellRestore {
    fn created_ts_label(env: &MysqlEnv, id: i64, seed_value: &str) -> Self {
        Self {
            config: mutation_config(env),
            database: env.database.clone(),
            table: "created_ts",
            request: CellUpdateRequest {
                target_column: "label".to_owned(),
                primary_key_values: vec![PrimaryKeyValue {
                    column: "id".to_owned(),
                    value: id.to_string(),
                }],
                new_value: Some(seed_value.to_owned()),
            },
            restored: false,
        }
    }
}

impl Drop for CellRestore {
    fn drop(&mut self) {
        if self.restored {
            return;
        }
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
        else {
            return;
        };
        if let Ok(explorer) = runtime.block_on(MySqlExplorer::connect(&self.config)) {
            let _ =
                runtime.block_on(explorer.update_cell(&self.database, self.table, &self.request));
        }
    }
}

// ---------------------------------------------------------------------------
// Page inspection helpers
// ---------------------------------------------------------------------------

fn column_index(page: &TablePageRecord, column_name: &str) -> usize {
    page.columns
        .as_ref()
        .expect("page carries columns")
        .iter()
        .position(|column| column.name == column_name)
        .unwrap_or_else(|| panic!("page lacks column {column_name}"))
}

fn bitmap_set(bitmap: &[u8], index: usize) -> bool {
    bitmap
        .get(index / 8)
        .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
}

fn int_at(page: &TablePageRecord, chunk_index: usize, row: usize) -> i64 {
    let chunk = &page.column_chunks[chunk_index];
    assert_eq!(chunk.kind, ColumnKind::SignedInteger, "expected int chunk");
    chunk.int64_values[row]
}

fn text_at(page: &TablePageRecord, chunk_index: usize, row: usize) -> Option<&str> {
    let chunk = &page.column_chunks[chunk_index];
    assert_eq!(chunk.kind, ColumnKind::Text, "expected text chunk");
    if bitmap_set(&chunk.null_bitmap, row) {
        None
    } else {
        Some(chunk.string_values[row].as_str())
    }
}

fn row_with_pk(page: &TablePageRecord, pk_column: &str, pk_value: i64) -> usize {
    let chunk_index = column_index(page, pk_column);
    let row_count = usize::try_from(page.row_count).expect("row count fits usize");
    (0..row_count)
        .find(|row| int_at(page, chunk_index, *row) == pk_value)
        .unwrap_or_else(|| panic!("page lacks row {pk_column}={pk_value}"))
}

fn text_for_pk(page: &TablePageRecord, pk_column: &str, pk_value: i64, column: &str) -> String {
    let chunk_index = column_index(page, column);
    let row = row_with_pk(page, pk_column, pk_value);
    text_at(page, chunk_index, row).map_or_else(
        || panic!("{column} for {pk_column}={pk_value} is unexpectedly NULL"),
        ToOwned::to_owned,
    )
}

fn label_of(page: &TablePageRecord, id: i64) -> String {
    text_for_pk(page, "id", id, "label")
}

fn column_names(columns: &[my_dbms_ffi::TableColumnRecord]) -> Vec<&str> {
    columns.iter().map(|column| column.name.as_str()).collect()
}

// ---------------------------------------------------------------------------
// 1. Relaunch freshness — the user's reported bug class
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn relaunch_serves_new_rows_while_first_engine_keeps_retained_snapshot() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let runtime = test_runtime();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "relaunch-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let request = browse_input(0);
    let stale_page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request.clone(),
            false,
            None,
        )
        .expect("first page loads");
    assert_eq!(label_of(&stale_page, 2), "middle");

    let explorer = connect_mutation_explorer(&runtime, &env);
    mutate_label_via_connector(&runtime, &explorer, &env.database, 2, "relaunch-mutated");
    let _restore = CellRestore::created_ts_label(&env, 2, "middle");

    let reopened = open_engine(&state_path);
    let fresh_page = reopened
        .browse_page_in_session(
            "tab-b".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request.clone(),
            false,
            None,
        )
        .expect("reopened engine fetches fresh data");
    assert_eq!(
        label_of(&fresh_page, 2),
        "relaunch-mutated",
        "a fresh process must observe committed rows"
    );

    let retained_page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request,
            false,
            None,
        )
        .expect("retained snapshot serves without refetch");
    assert_eq!(
        retained_page, stale_page,
        "the original engine must keep serving its retained snapshot"
    );
}

// ---------------------------------------------------------------------------
// 2. Explicit refresh bypasses the retained snapshot
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn explicit_refresh_bypasses_retained_snapshot_atomically() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let runtime = test_runtime();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "refresh-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let request = browse_input(0);
    engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request.clone(),
            false,
            None,
        )
        .expect("initial page loads");

    let explorer = connect_mutation_explorer(&runtime, &env);
    mutate_label_via_connector(&runtime, &explorer, &env.database, 3, "refresh-bypassed");
    let _restore = CellRestore::created_ts_label(&env, 3, "newest");

    let refreshed_page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request.clone(),
            true,
            None,
        )
        .expect("refresh loads");
    assert_eq!(label_of(&refreshed_page, 3), "refresh-bypassed");

    assert_eq!(
        engine
            .probe_table_session(
                "tab-a".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                request.clone(),
            )
            .expect("probe works"),
        Some(refreshed_page.schema_generation),
        "refresh must replace the retained snapshot in place"
    );
    let cached_page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request,
            false,
            None,
        )
        .expect("cached page serves");
    assert_eq!(
        cached_page, refreshed_page,
        "non-refresh after refresh must serve the replaced snapshot"
    );
}

// ---------------------------------------------------------------------------
// 3. External cell update + unrelated-table isolation
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn external_cell_update_reflected_on_next_honest_fetch_without_disturbing_other_tables() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let runtime = test_runtime();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "external-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let created_request = browse_input(0);
    let wide_request = TableBrowseInput {
        offset: 0,
        page_size: BrowsePageSize::Fifty,
        sort: None,
        filters: Vec::new(),
        default_sort: None,
    };
    let old_created_page = engine
        .browse_page_in_session(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            created_request.clone(),
            false,
            None,
        )
        .expect("created_ts page loads");
    assert_eq!(
        label_of(&old_created_page, 1),
        "oldest",
        "the retained snapshot must hold the seed value before mutation"
    );
    let old_wide_page = engine
        .browse_page_in_session(
            "tab-wide".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
            wide_request.clone(),
            false,
            None,
        )
        .expect("wide_rows page loads");

    let explorer = connect_mutation_explorer(&runtime, &env);
    mutate_label_via_connector(&runtime, &explorer, &env.database, 1, "externally-updated");
    let _restore = CellRestore::created_ts_label(&env, 1, "oldest");

    let honest_page = engine
        .browse_page_in_session(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            created_request.clone(),
            true,
            None,
        )
        .expect("honest fetch loads");
    assert_eq!(
        label_of(&honest_page, 1),
        "externally-updated",
        "an explicit refresh must reflect externally committed data"
    );
    let served_page = engine
        .browse_page_in_session(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            created_request,
            false,
            None,
        )
        .expect("replaced snapshot serves");
    assert_eq!(served_page, honest_page);

    assert_eq!(
        engine
            .probe_table_session(
                "tab-wide".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "wide_rows".to_owned(),
                wide_request.clone(),
            )
            .expect("probe works"),
        Some(old_wide_page.schema_generation),
        "unrelated retained snapshots must survive another table's refresh"
    );
    let restored_wide = engine
        .restore_table_session(
            "tab-wide".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
        )
        .expect("restore works")
        .expect("wide_rows session still held");
    assert_eq!(restored_wide.input, wide_request);
    assert_eq!(restored_wide.page, old_wide_page);
}

// ---------------------------------------------------------------------------
// 4. Update-through-engine invalidation (F-033)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn update_cell_through_own_engine_evicts_matching_table_snapshots_only() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "selfupdate-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let created_request = browse_input(0);
    let wide_request = TableBrowseInput {
        offset: 0,
        page_size: BrowsePageSize::Fifty,
        sort: None,
        filters: Vec::new(),
        default_sort: None,
    };
    engine
        .browse_page_in_session(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            created_request.clone(),
            false,
            None,
        )
        .expect("created_ts page loads");
    let old_wide_page = engine
        .browse_page_in_session(
            "tab-other".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
            wide_request.clone(),
            false,
            None,
        )
        .expect("wide_rows page loads");

    engine
        .update_cell(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            label_update(2, "engine-evicted"),
        )
        .expect("engine update succeeds");

    assert_eq!(
        engine
            .probe_table_session(
                "tab-created".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                created_request.clone(),
            )
            .expect("probe works"),
        None,
        "the engine's own update must evict that table's retained snapshots"
    );
    let refetched_page = engine
        .browse_page_in_session(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            created_request.clone(),
            false,
            None,
        )
        .expect("next fetch is honest");
    assert_eq!(label_of(&refetched_page, 2), "engine-evicted");

    // Restoring through the engine evicts again but must not disturb other tables.
    engine
        .update_cell(
            "tab-created".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            label_update(2, "middle"),
        )
        .expect("seed restore update succeeds");
    assert_eq!(
        engine
            .probe_table_session(
                "tab-other".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "wide_rows".to_owned(),
                wide_request.clone(),
            )
            .expect("probe works"),
        Some(old_wide_page.schema_generation),
        "updates scoped to created_ts must leave other tables' sessions intact"
    );
}

// ---------------------------------------------------------------------------
// 5. Schema-refresh invalidation across session cache and durable schema cache
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn refresh_table_schema_updates_durable_cache_evicts_pages_and_is_visible_across_engines() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine1 = open_engine(&state_path);
    let profile = engine1
        .save_profile(profile_input(
            &env,
            "schema-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    // Populates the durable schema cache with the seed shape.
    let seed_columns = engine1
        .describe_table(
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("seed describe");
    assert!(!column_names(&seed_columns).contains(&"temp_marker"));

    let mut column_guard = AddedColumn::arm(&env, &env.database, "created_ts", "temp_marker");

    // A fresh process serves the stale durable cache instead of live MySQL,
    // proving describe_table reads the SQLite schema cache when present.
    let engine2 = open_engine(&state_path);
    let stale_columns = engine2
        .describe_table(
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("stale describe");
    assert!(
        !column_names(&stale_columns).contains(&"temp_marker"),
        "fresh process must serve the durable schema cache"
    );

    let request = browse_input(0);
    engine1
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            request.clone(),
            false,
            None,
        )
        .expect("page caches");

    let refreshed_columns = engine1
        .refresh_table_schema(
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("schema refreshes");
    assert!(column_names(&refreshed_columns).contains(&"temp_marker"));
    assert_eq!(
        engine1
            .probe_table_session(
                "tab-a".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                request.clone(),
            )
            .expect("probe works"),
        None,
        "schema refresh must evict that table's cached pages"
    );

    let durable_columns = engine2
        .describe_table(
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("durable describe");
    assert!(
        column_names(&durable_columns).contains(&"temp_marker"),
        "refresh must write through so another process sees the new columns"
    );

    // Restore the live seed shape and resync the durable cache.
    mysql_ddl(
        &env.password,
        &[format!(
            "ALTER TABLE `{}`.`created_ts` DROP COLUMN `temp_marker`",
            env.database
        )],
    );
    column_guard.disarm();
    let restored_columns = engine1
        .refresh_table_schema(
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("post-cleanup schema refresh");
    assert!(!column_names(&restored_columns).contains(&"temp_marker"));
}

// ---------------------------------------------------------------------------
// 6. Save-profile teardown scoped to that profile
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn saving_profile_tears_down_its_caches_while_other_profiles_keep_theirs() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let main_input = profile_input(
        &env,
        "teardown-main",
        Some(&env.database),
        ProfileAccessMode::ReadWrite,
    );
    let main_profile = engine.save_profile(main_input.clone()).expect("main saves");
    let extra_input = profile_input(
        &env,
        "teardown-extra",
        Some(EXTRA_DATABASE),
        ProfileAccessMode::ReadWrite,
    );
    let extra_profile = engine.save_profile(extra_input).expect("extra saves");

    engine
        .browse_page_in_session(
            "tab-main".to_owned(),
            main_profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            browse_input(0),
            false,
            None,
        )
        .expect("main session warms");
    let extra_page = engine
        .browse_page_in_session(
            "tab-extra".to_owned(),
            extra_profile.id.clone(),
            EXTRA_DATABASE.to_owned(),
            "lonely".to_owned(),
            browse_input(0),
            false,
            None,
        )
        .expect("extra session warms");
    engine
        .search_database_catalog(main_profile.id.clone(), None, false)
        .expect("main catalog caches");
    let extra_cached_catalog = engine
        .search_database_catalog(extra_profile.id.clone(), None, false)
        .expect("extra catalog caches");

    let _scratch = ScratchDatabase::create(&env, "mydbms_it_scratch_save");
    engine
        .save_profile(main_input)
        .expect("re-saving the main profile");

    let main_request = browse_input(0);
    assert_eq!(
        engine
            .probe_table_session(
                "tab-main".to_owned(),
                main_profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                main_request.clone(),
            )
            .expect("probe works"),
        None,
        "saving a profile must drop its retained sessions"
    );
    assert_eq!(
        engine
            .restore_table_session(
                "tab-main".to_owned(),
                main_profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
            )
            .expect("restore works"),
        None,
    );

    let rescanned_main = engine
        .search_database_catalog(main_profile.id.clone(), None, false)
        .expect("main catalog rescans");
    assert!(
        rescanned_main
            .databases
            .contains(&"mydbms_it_scratch_save".to_owned()),
        "the re-saved profile's durable catalog cache must be invalidated"
    );

    let extra_request = browse_input(0);
    assert_eq!(
        engine
            .probe_table_session(
                "tab-extra".to_owned(),
                extra_profile.id.clone(),
                EXTRA_DATABASE.to_owned(),
                "lonely".to_owned(),
                extra_request.clone(),
            )
            .expect("probe works"),
        Some(extra_page.schema_generation),
        "the other profile's retained session must survive"
    );
    let restored_extra = engine
        .restore_table_session(
            "tab-extra".to_owned(),
            extra_profile.id.clone(),
            EXTRA_DATABASE.to_owned(),
            "lonely".to_owned(),
        )
        .expect("restore works")
        .expect("extra session still held");
    assert_eq!(restored_extra.page, extra_page);
    assert_eq!(
        engine
            .search_database_catalog(extra_profile.id.clone(), None, false)
            .expect("extra catalog reads"),
        extra_cached_catalog,
        "the other profile's durable catalog cache must stay stale and intact"
    );
    assert_eq!(
        engine
            .list_profiles()
            .expect("profiles list")
            .iter()
            .map(|profile| profile.id.as_str())
            .collect::<Vec<_>>(),
        ["teardown-extra", "teardown-main"],
    );
}

// ---------------------------------------------------------------------------
// 7. Delete-profile teardown
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn deleting_profile_removes_every_dependent_path_cleanly() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile_id = "delete-main".to_owned();
    engine
        .save_profile(profile_input(
            &env,
            &profile_id,
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");
    engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile_id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            browse_input(0),
            false,
            None,
        )
        .expect("session warms");
    engine
        .record_recent_database(profile_id.clone(), env.database.clone())
        .expect("recent records");

    assert!(engine.delete_profile(profile_id.clone()).expect("deletes"));
    assert!(
        engine.list_profiles().expect("profiles list").is_empty(),
        "the deleted profile must vanish from durable state"
    );

    let request = browse_input(0);
    assert_eq!(
        engine
            .probe_table_session(
                "tab-a".to_owned(),
                profile_id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                request.clone(),
            )
            .expect("probe works"),
        None
    );
    assert!(matches!(
        engine.recent_databases(profile_id.clone()),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.update_cell(
            "tab-a".to_owned(),
            profile_id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            label_update(2, "blocked"),
        ),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.search_database_catalog(profile_id.clone(), None, false),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.table_catalog(profile_id.clone(), env.database.clone(), false),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.describe_table(
            profile_id.clone(),
            env.database.clone(),
            "created_ts".to_owned()
        ),
        Err(ExplorerError::ProfileNotFound)
    ));

    // A fresh process agrees: nothing for this profile survives anywhere.
    let reopened = open_engine(&state_path);
    assert!(reopened.list_profiles().expect("profiles list").is_empty());
    assert_eq!(
        reopened
            .restore_table_session(
                "tab-a".to_owned(),
                profile_id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
            )
            .expect("restore works"),
        None
    );

    assert!(
        !engine
            .delete_profile(profile_id)
            .expect("second delete reports absence"),
        "deleting a missing profile must report false"
    );
}

// ---------------------------------------------------------------------------
// 8. Durable database-catalog cache survives reopen and staleness
//
// Design choice: proving "served from SQLite without hitting MySQL" without
// network controls relies on the cache's designed staleness semantics. The
// catalog is fetched once and persisted by engine1; a scratch database is
// then created out-of-band; a reopened engine2 must still serve the cached
// list (which lacks the scratch database) until an explicit refresh pulls it.
// Serving the stale list after the server state changed is only possible if
// the answer came from SQLite.
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn durable_database_catalog_survives_reopen_and_staleness_until_explicit_refresh() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine1 = open_engine(&state_path);
    let profile = engine1
        .save_profile(profile_input(
            &env,
            "catalog-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let initial_catalog = engine1
        .search_database_catalog(profile.id.clone(), None, false)
        .expect("first catalog fetch persists the cache");
    assert!(initial_catalog.databases.contains(&env.database));
    assert!(initial_catalog
        .databases
        .contains(&EXTRA_DATABASE.to_owned()));

    // Cross-check the durable row through a second SQLite handle before any
    // reopen: the fetch above must have persisted what it served.
    let persisted = PersistentStore::open_file(Path::new(&state_path))
        .expect("second store handle opens")
        .database_catalog_cache()
        .read(&ConnectionProfileId::new(&profile.id))
        .expect("catalog cache reads")
        .expect("catalog cache row exists");
    assert_eq!(persisted.databases, initial_catalog.databases);

    let _scratch = ScratchDatabase::create(&env, "mydbms_it_scratch_cat");

    let engine2 = open_engine(&state_path);
    let cached_catalog = engine2
        .search_database_catalog(profile.id.clone(), None, false)
        .expect("reopened engine serves its durable cache");
    assert_eq!(cached_catalog.databases, initial_catalog.databases);
    assert_eq!(cached_catalog.has_more, initial_catalog.has_more);
    assert!(!cached_catalog
        .databases
        .contains(&"mydbms_it_scratch_cat".to_owned()));

    let refreshed_catalog = engine2
        .search_database_catalog(profile.id.clone(), None, true)
        .expect("refresh fetches live");
    assert!(
        refreshed_catalog
            .databases
            .contains(&"mydbms_it_scratch_cat".to_owned()),
        "explicit refresh must bypass the durable cache"
    );

    let filtered_cached = engine2
        .search_database_catalog(profile.id.clone(), Some(env.database.clone()), false)
        .expect("filtered search over the refreshed cache");
    assert!(
        filtered_cached.databases.contains(&env.database),
        "filtered search over the durable cache must keep exact hits"
    );
    assert!(!filtered_cached.has_more);
}

// ---------------------------------------------------------------------------
// 9. Session-cache request identity (13 single-field mutations all miss)
// ---------------------------------------------------------------------------

fn probe_base_request() -> TableBrowseInput {
    TableBrowseInput {
        offset: 25,
        page_size: BrowsePageSize::Fifty,
        sort: Some(TableSortInput {
            column: "id".to_owned(),
            direction: TableSortDirection::Ascending,
        }),
        filters: vec![TableFilterInput {
            column: "label".to_owned(),
            operator: TableFilterOperator::Equal,
            value: Some("oldest".to_owned()),
            second_value: None,
        }],
        default_sort: Some(TableSortInput {
            column: "updated_at".to_owned(),
            direction: TableSortDirection::Descending,
        }),
    }
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn session_probe_hits_only_for_byte_identical_browse_requests() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "probe-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let base = probe_base_request();
    let page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            base.clone(),
            false,
            None,
        )
        .expect("base request caches");

    let probe = |input: &TableBrowseInput| -> Option<u64> {
        engine
            .probe_table_session(
                "tab-a".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                input.clone(),
            )
            .expect("probe works")
    };
    assert_eq!(
        probe(&base),
        Some(page.schema_generation),
        "the byte-identical request must hit"
    );

    let mut variants: Vec<(&str, TableBrowseInput)> = Vec::new();

    let mut variant = base.clone();
    variant.offset += 1;
    variants.push(("offset", variant));

    let mut variant = base.clone();
    variant.page_size = BrowsePageSize::OneHundred;
    variants.push(("page_size", variant));

    let mut variant = base.clone();
    variant.sort = None;
    variants.push(("sort_removed", variant));

    let mut variant = base.clone();
    variant.sort = Some(TableSortInput {
        column: "updated_at".to_owned(),
        direction: TableSortDirection::Ascending,
    });
    variants.push(("sort_column", variant));

    let mut variant = base.clone();
    variant.sort = Some(TableSortInput {
        column: "id".to_owned(),
        direction: TableSortDirection::Descending,
    });
    variants.push(("sort_direction", variant));

    let mut variant = base.clone();
    variant.filters.clear();
    variants.push(("filters_removed", variant));

    let mut variant = base.clone();
    variant.filters[0].column = "id".to_owned();
    variants.push(("filter_column", variant));

    let mut variant = base.clone();
    variant.filters[0].operator = TableFilterOperator::NotEqual;
    variants.push(("filter_operator", variant));

    let mut variant = base.clone();
    variant.filters[0].value = None;
    variants.push(("filter_value_removed", variant));

    let mut variant = base.clone();
    variant.filters[0].value = Some("middle".to_owned());
    variants.push(("filter_value", variant));

    let mut variant = base.clone();
    variant.default_sort = None;
    variants.push(("default_sort_removed", variant));

    let mut variant = base.clone();
    variant.default_sort = Some(TableSortInput {
        column: "timecreated".to_owned(),
        direction: TableSortDirection::Descending,
    });
    variants.push(("default_sort_column", variant));

    let mut variant = base.clone();
    variant.default_sort = Some(TableSortInput {
        column: "updated_at".to_owned(),
        direction: TableSortDirection::Ascending,
    });
    variants.push(("default_sort_direction", variant));

    assert_eq!(variants.len(), 13);
    for (name, input) in &variants {
        assert_eq!(probe(input), None, "{name} mutation must miss");
    }

    assert_eq!(
        probe(&base),
        Some(page.schema_generation),
        "misses must leave the cached entry untouched"
    );
}

// ---------------------------------------------------------------------------
// 10. Session-cache capacity behavior through the public engine API
//
// The byte-budget LRU rules (recency-protected survivor, oversized single
// entry refused without evicting others) are pinned exactly by in-crate unit
// tests against `TableSessionCache`: reaching the 128 MiB budget through
// public FFI calls would mean transferring more than 128 MiB of live rows,
// which is exactly what this engine refuses to do. What the public surface
// can and must prove here: many distinct tab sessions coexist, each keeps
// its own snapshot keyed by its request, and re-browsing one key replaces
// that entry in place without disturbing any other key.
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn session_cache_holds_many_tab_entries_and_replaces_in_place_through_engine_api() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "capacity-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let fill_count = 24_u64;
    let mut retained: Vec<(String, TableBrowseInput, TablePageRecord)> = Vec::new();
    for index in 0..fill_count {
        let request = browse_input(index * 25);
        let page = engine
            .browse_page_in_session(
                format!("tab-fill-{index}"),
                profile.id.clone(),
                env.database.clone(),
                "wide_rows".to_owned(),
                request.clone(),
                false,
                None,
            )
            .expect("fill page loads");
        retained.push((format!("tab-fill-{index}"), request, page));
    }

    let probe = |session_id: &str, request: &TableBrowseInput| -> Option<u64> {
        engine
            .probe_table_session(
                session_id.to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "wide_rows".to_owned(),
                request.clone(),
            )
            .expect("probe works")
    };
    for (session_id, request, page) in &retained {
        assert_eq!(probe(session_id, request), Some(page.schema_generation));
    }

    let replaced_index = 5_usize;
    let (replaced_session, original_request, _) = &retained[replaced_index];
    // A different browse control on the same key must evict-and-replace the
    // single retained entry: only the latest request per key survives.
    let narrowing_request = TableBrowseInput {
        filters: vec![TableFilterInput {
            column: "grp".to_owned(),
            operator: TableFilterOperator::Equal,
            value: Some("1".to_owned()),
            second_value: None,
        }],
        ..browse_input(0)
    };
    let replaced_page = engine
        .browse_page_in_session(
            replaced_session.clone(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
            narrowing_request.clone(),
            false,
            None,
        )
        .expect("narrowed fetch loads");

    assert_eq!(
        probe(replaced_session, original_request),
        None,
        "the old request must no longer be served after replacement"
    );
    assert_eq!(
        probe(replaced_session, &narrowing_request),
        Some(replaced_page.schema_generation),
        "the latest request per key is the one that survives"
    );

    for (index, (session_id, request, page)) in retained.iter().enumerate() {
        if index == replaced_index {
            continue;
        }
        assert_eq!(
            probe(session_id, request),
            Some(page.schema_generation),
            "entry {index} must keep its own snapshot"
        );
    }
    let restored_replaced = engine
        .restore_table_session(
            replaced_session.clone(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
        )
        .expect("restore works")
        .expect("replacement still held");
    assert_eq!(restored_replaced.input, narrowing_request);
    assert_eq!(restored_replaced.page, replaced_page);
}

// ---------------------------------------------------------------------------
// 11. Tab isolation and exact-scope clearing
// ---------------------------------------------------------------------------

fn sorted_browse_input(column: &str, direction: TableSortDirection) -> TableBrowseInput {
    TableBrowseInput {
        offset: 0,
        page_size: BrowsePageSize::TwentyFive,
        sort: Some(TableSortInput {
            column: column.to_owned(),
            direction,
        }),
        filters: Vec::new(),
        default_sort: None,
    }
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn tabs_hold_independent_snapshots_and_clear_releases_exactly_one() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let runtime = test_runtime();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "tabs-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let ascending_request = sorted_browse_input("id", TableSortDirection::Ascending);
    let descending_request = sorted_browse_input("id", TableSortDirection::Descending);
    let ascending_page = engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            ascending_request.clone(),
            false,
            None,
        )
        .expect("ascending page loads");
    let descending_page = engine
        .browse_page_in_session(
            "tab-b".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            descending_request.clone(),
            false,
            None,
        )
        .expect("descending page loads");
    let other_table_request = browse_input(0);
    let other_table_page = engine
        .browse_page_in_session(
            "tab-c".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "wide_rows".to_owned(),
            other_table_request.clone(),
            false,
            None,
        )
        .expect("wide_rows page loads");

    assert_eq!(
        int_at(&ascending_page, column_index(&ascending_page, "id"), 0),
        1,
        "tab-a holds its own ascending snapshot"
    );
    assert_eq!(
        int_at(&descending_page, column_index(&descending_page, "id"), 0),
        3,
        "tab-b holds its own independent snapshot of the same table"
    );

    let explorer = connect_mutation_explorer(&runtime, &env);
    mutate_label_via_connector(&runtime, &explorer, &env.database, 1, "tab-isolated");
    let _restore = CellRestore::created_ts_label(&env, 1, "oldest");

    engine
        .clear_table_session("tab-a".to_owned())
        .expect("clear succeeds");
    assert_eq!(
        engine
            .probe_table_session(
                "tab-a".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                ascending_request.clone(),
            )
            .expect("probe works"),
        None,
        "clearing tab-a must release exactly that tab's sessions"
    );
    assert_eq!(
        engine
            .probe_table_session(
                "tab-b".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                descending_request.clone(),
            )
            .expect("probe works"),
        Some(descending_page.schema_generation)
    );
    assert_eq!(
        engine
            .probe_table_session(
                "tab-c".to_owned(),
                profile.id.clone(),
                env.database.clone(),
                "wide_rows".to_owned(),
                other_table_request.clone(),
            )
            .expect("probe works"),
        Some(other_table_page.schema_generation)
    );
    let restored_descending = engine
        .restore_table_session(
            "tab-b".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
        )
        .expect("restore works")
        .expect("tab-b snapshot untouched by tab-a's clear");
    assert_eq!(restored_descending.page, descending_page);

    let fresh_descending = engine
        .browse_page_in_session(
            "tab-b".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            descending_request,
            true,
            None,
        )
        .expect("explicit refresh loads");
    assert_eq!(
        label_of(&fresh_descending, 1),
        "tab-isolated",
        "an explicit refresh on a surviving tab reflects committed data"
    );
}

// ---------------------------------------------------------------------------
// 12. Recents durability
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn recent_databases_are_bounded_newest_first_and_durable_across_reopen() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "recents-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    for database in [
        "tenant_alpha",
        "tenant_beta",
        "tenant_gamma",
        "tenant_delta",
        "tenant_epsilon",
        "tenant_zeta",
    ] {
        engine
            .record_recent_database(profile.id.clone(), database.to_owned())
            .expect("recent records");
    }
    assert_eq!(
        engine
            .recent_databases(profile.id.clone())
            .expect("recents read"),
        [
            "tenant_zeta",
            "tenant_epsilon",
            "tenant_delta",
            "tenant_gamma",
            "tenant_beta"
        ],
        "recents are bounded to five, newest first"
    );

    let reopened = open_engine(&state_path);
    assert_eq!(
        reopened
            .recent_databases(profile.id.clone())
            .expect("reopened recents read"),
        [
            "tenant_zeta",
            "tenant_epsilon",
            "tenant_delta",
            "tenant_gamma",
            "tenant_beta"
        ],
        "recents survive an app relaunch"
    );
    reopened
        .record_recent_database(profile.id.clone(), "tenant_beta".to_owned())
        .expect("duplicate promotes");
    assert_eq!(
        reopened
            .recent_databases(profile.id)
            .expect("promoted list"),
        [
            "tenant_beta",
            "tenant_zeta",
            "tenant_epsilon",
            "tenant_delta",
            "tenant_gamma"
        ]
    );
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn recent_quick_connects_are_global_bounded_and_durable_across_reopen() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "quick-connects-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    for index in 0..11 {
        engine
            .record_recent_quick_connect(
                profile.id.clone(),
                format!("tenant_{index}"),
                format!("table_{index}"),
            )
            .expect("quick-connect records");
    }
    engine
        .record_recent_quick_connect(
            profile.id.clone(),
            "tenant_2".to_owned(),
            "latest_table".to_owned(),
        )
        .expect("duplicate promotes and updates table");

    let destinations = engine
        .recent_quick_connects()
        .expect("quick-connect list succeeds");
    assert_eq!(destinations.len(), 10);
    assert_eq!(destinations[0].database_name, "tenant_2");
    assert_eq!(destinations[0].table_name, "latest_table");
    assert!(!destinations
        .iter()
        .any(|destination| destination.database_name == "tenant_0"));

    let reopened = open_engine(&state_path);
    assert_eq!(
        reopened.recent_quick_connects().expect("reopened list"),
        destinations
    );
    assert!(reopened
        .delete_profile(profile.id)
        .expect("profile deletes"));
    assert!(reopened
        .recent_quick_connects()
        .expect("list after delete")
        .is_empty());
}

// ---------------------------------------------------------------------------
// 13. Settings durability
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn app_settings_are_durable_across_reopen_and_enforce_value_bounds() {
    let (_state_dir, state_path) = state_dir();

    let engine = open_engine(&state_path);
    engine
        .write_app_setting("startup.mode".to_owned(), "resume".to_owned())
        .expect("startup mode writes");
    engine
        .write_app_setting("ui.timestamp_default".to_owned(), "server-local".to_owned())
        .expect("timestamp default writes");
    assert_eq!(
        engine
            .read_app_setting("startup.mode".to_owned())
            .expect("read works"),
        Some("resume".to_owned())
    );

    let reopened = open_engine(&state_path);
    assert_eq!(
        reopened
            .read_app_setting("startup.mode".to_owned())
            .expect("read works"),
        Some("resume".to_owned()),
        "settings survive an app relaunch"
    );
    assert_eq!(
        reopened
            .read_app_setting("ui.timestamp_default".to_owned())
            .expect("read works"),
        Some("server-local".to_owned())
    );

    let oversized = "x".repeat(MAX_APP_SETTING_VALUE_BYTES + 1);
    assert!(
        matches!(
            reopened.write_app_setting("startup.mode".to_owned(), oversized),
            Err(ExplorerError::InvalidProfile)
        ),
        "values above the FFI bound must be rejected"
    );
    assert!(
        matches!(
            reopened.write_app_setting(String::new(), "value".to_owned()),
            Err(ExplorerError::InvalidProfile)
        ),
        "empty keys must be rejected"
    );
    assert_eq!(
        reopened
            .read_app_setting("startup.mode".to_owned())
            .expect("read works"),
        Some("resume".to_owned()),
        "rejected writes leave stored values untouched"
    );
}

// ---------------------------------------------------------------------------
// 14. Restore degradation when referenced state disappears (F-057)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn deleting_a_referenced_profile_degrades_restore_dependencies_gracefully() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let _fixture_lock = lock_fixture_writes();

    let engine = open_engine(&state_path);
    let profile_id = "restore-main".to_owned();
    engine
        .save_profile(profile_input(
            &env,
            &profile_id,
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");
    engine
        .browse_page_in_session(
            "tab-a".to_owned(),
            profile_id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            browse_input(0),
            false,
            None,
        )
        .expect("session warms");
    let snapshot_json = format!(
        r#"{{"profile_id":"{profile_id}","database":"{database}","table":"created_ts"}}"#,
        database = env.database.clone()
    );
    engine
        .write_app_setting("workspace.tab_snapshot".to_owned(), snapshot_json.clone())
        .expect("snapshot setting writes");

    assert!(
        engine.delete_profile(profile_id.clone()).expect("deletes"),
        "the referenced profile exists before deletion"
    );

    // Every restore dependency degrades cleanly instead of panicking.
    assert!(engine.list_profiles().expect("profiles list").is_empty());
    assert_eq!(
        engine
            .restore_table_session(
                "tab-a".to_owned(),
                profile_id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
            )
            .expect("restore degrades to none"),
        None
    );
    assert!(matches!(
        engine.recent_databases(profile_id.clone()),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.table_catalog(profile_id.clone(), env.database.clone(), false),
        Err(ExplorerError::ProfileNotFound)
    ));
    assert!(matches!(
        engine.describe_table(
            profile_id.clone(),
            env.database.clone(),
            "created_ts".to_owned()
        ),
        Err(ExplorerError::ProfileNotFound)
    ));

    // The durable setting blob survives; restore orchestration consults the
    // profile/catalog lookups pinned above to discover the missing target.
    assert_eq!(
        engine
            .read_app_setting("workspace.tab_snapshot".to_owned())
            .expect("setting survives"),
        Some(snapshot_json)
    );
}

// ---------------------------------------------------------------------------
// 15. Read-only depth (F-009) and query guard (F-045)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn read_only_policy_blocks_writes_and_query_guard_runs_inserts_on_read_write() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let runtime = test_runtime();

    let engine = open_engine(&state_path);

    // A dead port proves rejection happens before any connection attempt:
    // connecting first would surface as Connection, not ReadOnly.
    let mut unreachable_input = profile_input(
        &env,
        "ro-unreachable",
        Some(&env.database),
        ProfileAccessMode::ReadOnly,
    );
    unreachable_input.port = 1;
    let unreachable_profile = engine
        .save_profile(unreachable_input)
        .expect("unreachable profile saves");
    assert!(
        matches!(
            engine.update_cell(
                "tab-ro".to_owned(),
                unreachable_profile.id.clone(),
                env.database.clone(),
                "created_ts".to_owned(),
                label_update(2, "blocked"),
            ),
            Err(ExplorerError::ReadOnly)
        ),
        "the FFI must reject read-only writes without spinning up a pool"
    );

    let readonly_profile = engine
        .save_profile(profile_input(
            &env,
            "ro-real",
            Some(&env.database),
            ProfileAccessMode::ReadOnly,
        ))
        .expect("read-only profile saves");
    let browsed = engine
        .browse_first_page(
            readonly_profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            25,
        )
        .expect("read-only browsing stays available");
    assert!(browsed.row_count >= 1);
    assert!(matches!(
        engine.update_cell(
            "tab-ro".to_owned(),
            readonly_profile.id.clone(),
            env.database.clone(),
            "created_ts".to_owned(),
            label_update(2, "blocked"),
        ),
        Err(ExplorerError::ReadOnly)
    ));

    // Connector-level defense in depth beneath the FFI policy check.
    let readonly_config = ConnectionConfig {
        host: env.host.clone(),
        port: env.port,
        username: env.username.clone(),
        password: env.password.clone(),
        access_mode: AccessMode::ReadOnly,
        tls_mode: TlsMode::Disabled,
        connect_timeout_secs: None,
        query_timeout_secs: None,
    };
    let readonly_explorer = runtime
        .block_on(MySqlExplorer::connect(&readonly_config))
        .expect("read-only connector connects");
    let connector_result = runtime.block_on(readonly_explorer.update_cell(
        &env.database,
        "created_ts",
        &CellUpdateRequest {
            target_column: "label".to_owned(),
            primary_key_values: vec![PrimaryKeyValue {
                column: "id".to_owned(),
                value: "2".to_owned(),
            }],
            new_value: Some("blocked".to_owned()),
        },
    ));
    assert!(
        matches!(connector_result, Err(ConnectorError::ReadOnly)),
        "the connector must re-check access policy independently"
    );

    // Read-write profiles run writes (F-045/T-059): the INSERT succeeds with
    // a status page instead of `InvalidQuery`. Everything runs in a scratch
    // database — never the shared fixtures — so parallel catalog and tab
    // tests stay order-independent even if this test panics mid-way; the
    // scratch name avoids the `dbms_it` fragment other tests filter on.
    let write_profile = engine
        .save_profile(profile_input(
            &env,
            "rw-query",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("read-write profile saves");
    let _ = engine.execute_query(
        write_profile.id.clone(),
        env.database.clone(),
        QueryInput {
            sql: format!("DROP DATABASE IF EXISTS {PROBE_DB}"),
            row_limit: 10,
        },
    );
    let create_db = engine
        .execute_query(
            write_profile.id.clone(),
            env.database.clone(),
            QueryInput {
                sql: format!("CREATE DATABASE {PROBE_DB}"),
                row_limit: 10,
            },
        )
        .expect("CREATE DATABASE runs");
    assert_eq!(create_db.row_count, 1);
    let create_table = engine
        .execute_query(
            write_profile.id.clone(),
            env.database.clone(),
            QueryInput {
                sql: format!(
                    "CREATE TABLE {PROBE_DB}.t (id INT PRIMARY KEY, label VARCHAR(50) NULL)"
                ),
                row_limit: 10,
            },
        )
        .expect("CREATE TABLE runs");
    assert_eq!(create_table.row_count, 1);
    let status_page = engine
        .execute_query(
            write_profile.id.clone(),
            env.database.clone(),
            QueryInput {
                sql: format!("INSERT INTO {PROBE_DB}.t (id, label) VALUES (99, 'nope')"),
                row_limit: 10,
            },
        )
        .expect("read-write INSERT runs");
    assert_eq!(status_page.row_count, 1);
    assert!(
        text_at(&status_page, column_index(&status_page, "result"), 0)
            .unwrap_or_default()
            .starts_with("OK, 1 row affected ("),
        "writes report a status page"
    );
    let probe_page = engine
        .execute_query(
            write_profile.id.clone(),
            env.database.clone(),
            QueryInput {
                sql: format!("SELECT id, label FROM {PROBE_DB}.t WHERE id = 99"),
                row_limit: 10,
            },
        )
        .expect("the inserted row reads back");
    assert_eq!(probe_page.row_count, 1);
    let drop_db = engine
        .execute_query(
            write_profile.id.clone(),
            env.database.clone(),
            QueryInput {
                sql: format!("DROP DATABASE {PROBE_DB}"),
                row_limit: 10,
            },
        )
        .expect("the scratch database is removed");
    assert_eq!(drop_db.row_count, 1);
    let select_page = engine
        .execute_query(
            write_profile.id,
            env.database.clone(),
            QueryInput {
                sql: "SELECT id, label FROM created_ts ORDER BY id LIMIT 3".to_owned(),
                row_limit: 3,
            },
        )
        .expect("reads stay allowed");
    assert_eq!(select_page.row_count, 3);
}

// ---------------------------------------------------------------------------
// 10. Overview stats and indexes ride the durable schema cache
// ---------------------------------------------------------------------------

fn persisted_schema(
    state_path: &str,
    profile_id: &str,
    database: &str,
    table: &str,
) -> Option<my_dbms_persistence::CachedTableSchema> {
    PersistentStore::open_file(Path::new(state_path))
        .expect("second store handle opens")
        .table_schema_cache()
        .read(&ConnectionProfileId::new(profile_id), database, table)
        .expect("schema cache reads")
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn overview_persists_stats_and_indexes_and_invalidation_clears_them() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();

    let engine = open_engine(&state_path);
    let profile_input = profile_input(
        &env,
        "overview-main",
        Some(&env.database),
        ProfileAccessMode::ReadWrite,
    );
    let profile = engine.save_profile(profile_input.clone()).expect("saves");

    let overview = engine
        .table_overview(
            profile.id.clone(),
            env.database.clone(),
            "stats_kitchen".to_owned(),
        )
        .expect("overview fetches");

    let persisted = persisted_schema(&state_path, &profile.id, &env.database, "stats_kitchen")
        .expect("overview fetch must write the schema-cache row through");
    assert!(!persisted.columns.is_empty());
    let stats = persisted
        .stats
        .as_ref()
        .expect("stats must persist alongside the overview");
    assert_eq!(stats.engine.as_deref(), Some("InnoDB"));
    assert_eq!(stats.charset.as_deref(), Some("utf8mb4"));
    assert_eq!(stats.row_format.as_deref(), Some("Dynamic"));
    assert!(stats.auto_increment_next.is_some());
    assert_eq!(
        persisted.indexes.len(),
        overview.indexes.len(),
        "every fetched index must persist"
    );
    let primary = persisted
        .indexes
        .iter()
        .find(|index| index.is_primary)
        .expect("primary key persists");
    assert_eq!(primary.name, "PRIMARY");
    assert!(primary.is_unique);

    // Refresh-schema invalidates the whole row and rewrites columns-only.
    engine
        .refresh_table_schema(
            profile.id.clone(),
            env.database.clone(),
            "stats_kitchen".to_owned(),
        )
        .expect("refresh works");
    let after_refresh = persisted_schema(&state_path, &profile.id, &env.database, "stats_kitchen")
        .expect("columns survive the refresh");
    assert!(!after_refresh.columns.is_empty());
    assert!(
        after_refresh.stats.is_none() && after_refresh.indexes.is_empty(),
        "refresh must clear stats and indexes with the row they shared"
    );

    // Repopulate, then a profile re-save must clear the row entirely.
    engine
        .table_overview(
            profile.id.clone(),
            env.database.clone(),
            "stats_kitchen".to_owned(),
        )
        .expect("second overview fetches");
    assert!(persisted_schema(&state_path, &profile.id, &env.database, "stats_kitchen").is_some());

    engine.save_profile(profile_input).expect("re-save");
    assert_eq!(
        persisted_schema(&state_path, &profile.id, &env.database, "stats_kitchen"),
        None,
        "profile re-save must tear down its durable schema-cache rows"
    );
}

// ---------------------------------------------------------------------------
// 16. Live schema diagnostics (missing primary key + charset mismatch)
//
// A dedicated scratch database keeps the exact catalogue assertions in the
// connector suite untouched. It carries a latin1 table without a primary key
// and a utf8mb4 table with one, so one bounded metadata scan must report the
// two distinct finding shapes and nothing for the healthy table.
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn schema_diagnostics_reports_missing_index_and_charset() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let scratch = ScratchDatabase::create(&env, "mydbms_schema_probe");
    mysql_ddl(
        &env.password,
        &[
            format!(
                "CREATE TABLE `{db}`.`legacy_events` (label VARCHAR(64)) \
                 ENGINE=InnoDB CHARACTER SET latin1 COLLATE latin1_swedish_ci",
                db = scratch.name
            ),
            format!(
                "CREATE TABLE `{db}`.`indexed_events` (id INT NOT NULL, PRIMARY KEY (id)) \
                 ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci",
                db = scratch.name
            ),
        ],
    );

    let engine = open_engine(&state_path);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "schema-diag-main",
            Some(&scratch.name),
            ProfileAccessMode::ReadOnly,
        ))
        .expect("profile saves");
    let scan = engine
        .scan_schema(profile.id.clone(), scratch.name.clone())
        .expect("schema scan runs");

    assert_eq!(scan.tables_examined, 2);
    assert!(!scan.truncated);

    let missing_pk = scan
        .findings
        .iter()
        .find(|finding| {
            finding.check_id == "no-primary-key" && finding.object_name == "legacy_events"
        })
        .expect("missing primary key finding");
    assert_eq!(missing_pk.severity, SchemaFindingSeverity::Warning);
    assert!(missing_pk
        .suggested_sql
        .as_deref()
        .is_some_and(|sql| sql.starts_with("ALTER TABLE") && sql.contains("PRIMARY KEY")));

    let charset = scan
        .findings
        .iter()
        .find(|finding| {
            finding.check_id == "collation-mismatch" && finding.object_name == "legacy_events"
        })
        .expect("charset mismatch finding");
    assert_eq!(charset.severity, SchemaFindingSeverity::Notice);
    assert!(charset.explanation.contains("latin1_swedish_ci"));
    assert!(charset
        .suggested_sql
        .as_deref()
        .is_some_and(|sql| sql.contains("CONVERT TO CHARACTER SET `latin1`")));

    assert!(
        scan.findings
            .iter()
            .all(|finding| finding.object_name != "indexed_events"),
        "the healthy table must produce no finding"
    );
}

// ---------------------------------------------------------------------------
// 17. Diagnostics capture through the FFI engine (spans + parameter handling)
//
// The recorder is memory-only and disabled by default. Enabling it from the
// test host must capture bounded statement spans; bound values are retained as
// display parameters only, never inlined into the SQL template, and error kinds
// stay stable categories without server text.
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn diagnostics_capture_records_spans_and_redacts_params() {
    let env = mysql_env();
    let (_state_dir, state_path) = state_dir();
    let engine = open_engine(&state_path);

    let initially = engine.diagnostics_snapshot(50);
    assert!(!initially.stats.enabled);
    assert!(initially.events.is_empty());

    engine.diagnostics_clear();
    engine.diagnostics_set_enabled(true);
    let profile = engine
        .save_profile(profile_input(
            &env,
            "diag-main",
            Some(&env.database),
            ProfileAccessMode::ReadWrite,
        ))
        .expect("profile saves");

    let sentinel = "DIAGNOSTICS_SENTINEL_🚀";
    let mut request = browse_input(0);
    request.filters = vec![TableFilterInput {
        column: "name".to_owned(),
        operator: TableFilterOperator::Contains,
        value: Some(sentinel.to_owned()),
        second_value: None,
    }];
    engine
        .browse_page_in_session(
            "tab-diag".to_owned(),
            profile.id.clone(),
            env.database.clone(),
            "background_workflow".to_owned(),
            request,
            false,
            None,
        )
        .expect("diagnostics browse succeeds");
    assert!(
        engine
            .execute_query(
                profile.id.clone(),
                env.database.clone(),
                QueryInput {
                    sql: "SELECT definitely_missing_column FROM wide_rows".to_owned(),
                    row_limit: 10,
                },
            )
            .is_err(),
        "a server-rejected statement must surface as an error"
    );

    let snapshot = engine.diagnostics_snapshot(100);
    assert!(snapshot.stats.enabled);
    assert!(snapshot.stats.statement_count >= 2);
    assert!(!snapshot.events.is_empty());

    let page = snapshot
        .events
        .iter()
        .find(|event| event.operation == "fetch table page")
        .expect("a browse must record a statement span");
    assert_eq!(page.database.as_deref(), Some(env.database.as_str()));
    assert_eq!(page.table.as_deref(), Some("background_workflow"));
    assert_eq!(page.outcome, DiagnosticsEventOutcome::Success);
    let sql = page.sql.as_deref().unwrap_or_default();
    assert!(sql.contains('?'), "SQL must be a bound template: {sql}");
    assert!(
        !sql.contains(sentinel),
        "a bound value must never be inlined into the SQL template"
    );
    assert!(
        page.parameters.iter().any(|value| value == sentinel),
        "the bound value is retained only in diagnostics display parameters"
    );

    let failed = snapshot
        .events
        .iter()
        .find(|event| event.outcome == DiagnosticsEventOutcome::Error)
        .expect("the rejected statement must record an error outcome");
    let kind = failed.error_kind.as_deref().unwrap_or_default();
    assert!(!kind.is_empty(), "errors carry a stable category");
    assert!(
        !kind.contains("definitely_missing_column"),
        "an error kind must not echo server text: {kind}"
    );

    engine.diagnostics_set_enabled(false);
    let after = engine.diagnostics_snapshot(50);
    assert!(!after.stats.enabled);
    assert!(
        after.events.is_empty(),
        "disabling must clear retained events"
    );
}
