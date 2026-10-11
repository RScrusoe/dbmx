//! Active-table completion against a live `MySQL` 8 container.
//!
//! The connector unit suite pins ranking and reference rules with fixed column
//! lists. This suite covers the boundary those cannot: `complete_sql` resolving
//! the browsed table's columns, and the columns of statement-referenced tables,
//! through the live connector and schema cache.
//!
//! Run through the harness (`./scripts/test-integration.sh`) or with the
//! `MYSQL_TEST_*` environment contract exported:
//! ```text
//! cargo test -p my-dbms-ffi --test completion_integration -- --ignored
//! ```

use std::{collections::BTreeSet, sync::Arc};

use my_dbms_ffi::{
    ConnectionProfileInput, ExplorerEngine, ProfileAccessMode, ProfileTlsMode, SqlCompletionKind,
    SqlCompletionRecord,
};

/// Fixture table with known columns in `mydbms_it` (see `tests/support/mysql_seed.sql`).
const CREATED_TS_COLUMNS: [&str; 4] = ["id", "label", "timecreated", "updated_at"];
/// Fixture table with a composite key; its columns share nothing with `created_ts`.
const COMPOSITE_PK_COLUMNS: [&str; 4] = ["tenant_id", "external_id", "note", "score"];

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

/// Opens a fresh engine on a temporary state file and saves one read-only
/// profile pointed at the fixture database, as the app does for a new connection.
fn engine_with_profile(env: &MysqlEnv) -> (tempfile::TempDir, Arc<ExplorerEngine>, String) {
    let state_dir = tempfile::tempdir().expect("temporary state directory");
    let state_path = state_dir
        .path()
        .join("state.sqlite")
        .to_string_lossy()
        .into_owned();
    let engine = ExplorerEngine::open(state_path).expect("engine opens");
    let profile = engine
        .save_profile(ConnectionProfileInput {
            id: "completion-main".to_owned(),
            name: "IT completion".to_owned(),
            host: env.host.clone(),
            port: env.port,
            username: env.username.clone(),
            password: env.password.clone(),
            replace_saved_password: true,
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Disabled,
            default_database: Some(env.database.clone()),
            folder: None,
        })
        .expect("profile saves");
    (state_dir, engine, profile.id)
}

fn labels_of_kind(
    items: &[SqlCompletionRecord],
    is_kind: fn(&SqlCompletionKind) -> bool,
) -> BTreeSet<String> {
    items
        .iter()
        .filter(|item| is_kind(&item.kind))
        .map(|item| item.label.clone())
        .collect()
}

fn column_labels(items: &[SqlCompletionRecord]) -> BTreeSet<String> {
    labels_of_kind(items, |kind| *kind == SqlCompletionKind::Column)
}

fn table_labels(items: &[SqlCompletionRecord]) -> BTreeSet<String> {
    labels_of_kind(items, |kind| *kind == SqlCompletionKind::Table)
}

fn expected(columns: &[&str]) -> BTreeSet<String> {
    columns.iter().map(|column| (*column).to_owned()).collect()
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn browsed_table_columns_come_from_live_metadata_while_statement_names_no_table() {
    let env = mysql_env();
    let (_state_dir, engine, profile_id) = engine_with_profile(&env);

    let items = engine
        .complete_sql(
            profile_id,
            env.database.clone(),
            "SELECT ".to_owned(),
            "SELECT ".len() as u64,
            Some("created_ts".to_owned()),
        )
        .expect("completion succeeds");

    assert_eq!(column_labels(&items), expected(&CREATED_TS_COLUMNS));
    assert!(items.iter().any(|item| item.label == "WHERE"));
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn browsed_table_qualifier_resolves_live_columns_before_any_from() {
    let env = mysql_env();
    let (_state_dir, engine, profile_id) = engine_with_profile(&env);
    let text = "SELECT created_ts.";

    let items = engine
        .complete_sql(
            profile_id,
            env.database.clone(),
            text.to_owned(),
            text.len() as u64,
            Some("created_ts".to_owned()),
        )
        .expect("completion succeeds");

    assert_eq!(column_labels(&items), expected(&CREATED_TS_COLUMNS));
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn statement_referenced_table_columns_win_over_browsed_table_live() {
    let env = mysql_env();
    let (_state_dir, engine, profile_id) = engine_with_profile(&env);

    let items = engine
        .complete_sql(
            profile_id,
            env.database.clone(),
            "SELECT  FROM composite_pk c".to_owned(),
            "SELECT ".len() as u64,
            Some("created_ts".to_owned()),
        )
        .expect("completion succeeds");

    let columns = column_labels(&items);
    assert_eq!(columns, expected(&COMPOSITE_PK_COLUMNS));
    assert!(!columns.contains("timecreated"));
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn browsed_table_missing_from_database_yields_keywords_without_columns() {
    let env = mysql_env();
    let (_state_dir, engine, profile_id) = engine_with_profile(&env);

    let items = engine
        .complete_sql(
            profile_id,
            env.database.clone(),
            "SELECT ".to_owned(),
            "SELECT ".len() as u64,
            Some("no_such_table".to_owned()),
        )
        .expect("completion succeeds for a stale browsed table");

    assert!(column_labels(&items).is_empty());
    assert!(items.iter().any(|item| item.label == "WHERE"));
}

#[test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
fn table_completion_without_browsed_table_still_lists_live_tables() {
    let env = mysql_env();
    let (_state_dir, engine, profile_id) = engine_with_profile(&env);
    let text = "SELECT * FROM created_";

    let items = engine
        .complete_sql(
            profile_id,
            env.database.clone(),
            text.to_owned(),
            text.len() as u64,
            None,
        )
        .expect("completion succeeds");

    assert!(table_labels(&items).contains("created_ts"));
    assert!(column_labels(&items).is_empty());
}
