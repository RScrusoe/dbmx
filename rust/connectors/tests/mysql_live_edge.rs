//! Ignored live-MySQL edge checks for server-version detection and fractional
//! DATETIME decoding. Uses the same variables as `mysql_integration.rs`, which
//! `scripts/test-integration.sh` exports; plain `cargo test` stays hermetic.

use std::env;

use my_dbms_connectors::{parse_mysql_version, DatabaseExplorer, MySqlExplorer, TableCellValue};
use my_dbms_domain::{AccessMode, ConnectionConfig, QueryRequest, TlsMode};

const FIXTURE_DB: &str = "mydbms_it";
const DEFAULT_PASSWORD: &str = "mydbms-test";

fn env_or(name: &str, fallback: &str) -> String {
    env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn live_config() -> ConnectionConfig {
    ConnectionConfig {
        host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
        port: env::var("MYSQL_TEST_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(13306),
        username: env_or("MYSQL_TEST_USERNAME", "root"),
        password: env_or("MYSQL_TEST_PASSWORD", DEFAULT_PASSWORD),
        access_mode: AccessMode::ReadWrite,
        tls_mode: TlsMode::Disabled,
        connect_timeout_secs: None,
        query_timeout_secs: None,
    }
}

async fn query(explorer: &MySqlExplorer, sql: impl Into<String>) -> Vec<Vec<TableCellValue>> {
    let sql = sql.into();
    explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: sql.clone(),
                row_limit: 10,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("query failed ({error:?}): {sql}"))
        .rows
}

fn cell_text(cell: &TableCellValue) -> Option<&str> {
    match cell {
        TableCellValue::Text { value, .. }
        | TableCellValue::Date(value)
        | TableCellValue::DateTime(value) => Some(value),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "requires live MySQL (see scripts/test-integration.sh)"]
async fn server_version_parses_to_mysql_8() {
    let explorer = MySqlExplorer::connect(&live_config())
        .await
        .expect("integration database should connect");
    let raw = query(&explorer, "SELECT VERSION() AS version")
        .await
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next())
        .and_then(|cell| cell_text(&cell).map(str::to_owned))
        .expect("VERSION() must return one text cell");
    assert!(parse_mysql_version(&raw).is_some(), "unparsed: {raw}");
    let version = explorer
        .server_version()
        .await
        .expect("server_version() must parse VERSION()");
    assert_eq!(version.major, 8, "expected MySQL 8.x, got {version:?}");
}

#[tokio::test]
#[ignore = "requires live MySQL (see scripts/test-integration.sh)"]
async fn datetime3_round_trips_with_full_precision() {
    let explorer = MySqlExplorer::connect(&live_config())
        .await
        .expect("integration database should connect");
    let candidates = query(
        &explorer,
        format!(
            "SELECT TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = '{FIXTURE_DB}' AND DATA_TYPE = 'datetime' \
             AND DATETIME_PRECISION = 3 LIMIT 1"
        ),
    )
    .await;
    let Some(row) = candidates.into_iter().next() else {
        eprintln!("skip: fixture has no DATETIME(3) column");
        return;
    };
    let mut texts = row.iter().filter_map(cell_text);
    let table = texts.next().expect("table name").to_owned();
    let column = texts.next().expect("column name").to_owned();
    let probe = "2024-01-15 10:20:30.123";

    query(
        &explorer,
        format!("INSERT INTO `{table}` (`{column}`) VALUES ('{probe}')"),
    )
    .await;
    let rows = query(
        &explorer,
        format!("SELECT `{column}` FROM `{table}` WHERE `{column}` = '{probe}' LIMIT 1"),
    )
    .await;
    let rendered = rows
        .into_iter()
        .next()
        .and_then(|row| row.into_iter().next())
        .expect("probe row must be readable");
    assert_eq!(
        rendered,
        TableCellValue::DateTime(probe.to_owned()),
        "the fractional seconds must survive browse and export rendering"
    );
}
