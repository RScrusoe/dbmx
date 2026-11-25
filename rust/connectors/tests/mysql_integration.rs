//! Live-MySQL integration suite for the connector layer.
//!
//! Run through `scripts/test-integration.sh` (or with its exported
//! `MYDBMS_TEST_MYSQL_URL` / `MYSQL_TEST_*` variables); every test is
//! individually ignored so plain `cargo test` stays hermetic.

use std::{env, sync::atomic::AtomicBool};

use my_dbms_connectors::{
    data_quality::{DataQualityInput, DataQualityMetricKind},
    ColumnDescription, ConnectorError, DatabaseExplorer, MySqlExplorer, TableCellValue, TablePage,
    MAX_QUERY_ROWS,
};
use my_dbms_domain::{
    AccessMode, CellReadRequest, CellUpdateRequest, ConnectionConfig, FilterOperator,
    PrimaryKeyValue, QueryRequest, RowDeleteRequest, SortDirection, TableBrowseRequest,
    TableExportRequest, TableFilter, TableSort, TlsMode,
};

const FIXTURE_DB: &str = "mydbms_it";
const EXTRA_DB: &str = "mydbms_it_extra";
const DEFAULT_PASSWORD: &str = "mydbms-test";
/// Scratch database for the write-status live test. Kept out of `FIXTURE_DB`
/// so parallel catalog tests keep their exact table list, and named to avoid
/// the `dbms_it` fragment the catalog-filter test matches on.
const PROBE_DB: &str = "mydbms_write_probe";

fn env_or(name: &str, fallback: &str) -> String {
    env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn test_port() -> u16 {
    env::var("MYSQL_TEST_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(13306)
}

fn password() -> String {
    env_or("MYSQL_TEST_PASSWORD", DEFAULT_PASSWORD)
}

fn config_with(access_mode: AccessMode, tls_mode: TlsMode, secret: &str) -> ConnectionConfig {
    ConnectionConfig {
        host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
        port: test_port(),
        username: env_or("MYSQL_TEST_USERNAME", "root"),
        password: secret.to_owned(),
        access_mode,
        tls_mode,
        connect_timeout_secs: None,
        query_timeout_secs: None,
    }
}

fn live_config() -> ConnectionConfig {
    config_with(AccessMode::ReadWrite, TlsMode::Disabled, &password())
}

async fn live_explorer() -> MySqlExplorer {
    MySqlExplorer::connect(&live_config())
        .await
        .expect("integration database should connect")
}

fn browse(page_size: u32) -> TableBrowseRequest {
    TableBrowseRequest {
        offset: 0,
        page_size,
        sort: None,
        filters: Vec::new(),
        default_sort: None,
    }
}

fn wide_request(offset: u64, page_size: u32) -> TableBrowseRequest {
    let mut request = browse(page_size);
    request.offset = offset;
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    request
}

async fn run_query(explorer: &MySqlExplorer, sql: &str) -> TablePage {
    explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: sql.to_owned(),
                row_limit: 10,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("expected success: {sql} ({error:?})"))
}

fn status_text(page: &TablePage) -> String {
    assert_eq!(page.columns.len(), 1);
    assert_eq!(page.columns[0].name, "result");
    assert_eq!(page.rows.len(), 1);
    match &page.rows[0][0] {
        TableCellValue::Text { value, truncated } => {
            assert!(!truncated);
            value.clone()
        }
        other => panic!("expected a status text cell, got {other:?}"),
    }
}

fn table_sort(column: &str, direction: SortDirection) -> TableSort {
    TableSort {
        column: column.to_owned(),
        direction,
    }
}

fn filter(column: &str, operator: FilterOperator, value: Option<&str>) -> TableFilter {
    TableFilter {
        column: column.to_owned(),
        operator,
        value: value.map(str::to_owned),
        second_value: None,
    }
}

fn filter2(
    column: &str,
    operator: FilterOperator,
    value: Option<&str>,
    second_value: Option<&str>,
) -> TableFilter {
    TableFilter {
        column: column.to_owned(),
        operator,
        value: value.map(str::to_owned),
        second_value: second_value.map(str::to_owned),
    }
}

fn pk(column: &str, value: &str) -> PrimaryKeyValue {
    PrimaryKeyValue {
        column: column.to_owned(),
        value: value.to_owned(),
    }
}

async fn wide_page(explorer: &MySqlExplorer, filters: Vec<TableFilter>) -> TablePage {
    let mut request = browse(100);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    request.filters = filters;
    explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &request)
        .await
        .expect("advanced filter must run")
}

fn expect_unsigned(cell: &TableCellValue) -> u64 {
    match cell {
        TableCellValue::UnsignedInteger(value) => *value,
        other => panic!("expected unsigned integer cell, got {other:?}"),
    }
}

fn expect_signed(cell: &TableCellValue) -> i64 {
    match cell {
        TableCellValue::SignedInteger(value) => *value,
        other => panic!("expected signed integer cell, got {other:?}"),
    }
}

fn expect_bool(cell: &TableCellValue) -> bool {
    match cell {
        TableCellValue::Boolean(value) => *value,
        other => panic!("expected boolean cell, got {other:?}"),
    }
}

fn expect_text(cell: &TableCellValue) -> (&str, bool) {
    match cell {
        TableCellValue::Text { value, truncated } => (value.as_str(), *truncated),
        other => panic!("expected text cell, got {other:?}"),
    }
}

fn expect_bytes(cell: &TableCellValue) -> (&[u8], bool) {
    match cell {
        TableCellValue::Bytes { value, truncated } => (value.as_slice(), *truncated),
        other => panic!("expected bytes cell, got {other:?}"),
    }
}

fn expect_decimal(cell: &TableCellValue) -> &str {
    match cell {
        TableCellValue::Decimal(value) => value.as_str(),
        other => panic!("expected decimal cell, got {other:?}"),
    }
}

fn expect_json(cell: &TableCellValue) -> (&str, bool) {
    match cell {
        TableCellValue::Json { value, truncated } => (value.as_str(), *truncated),
        other => panic!("expected json cell, got {other:?}"),
    }
}

fn expect_date(cell: &TableCellValue) -> &str {
    match cell {
        TableCellValue::Date(value) => value.as_str(),
        other => panic!("expected date cell, got {other:?}"),
    }
}

fn expect_datetime(cell: &TableCellValue) -> &str {
    match cell {
        TableCellValue::DateTime(value) => value.as_str(),
        other => panic!("expected datetime cell, got {other:?}"),
    }
}

fn expect_time(cell: &TableCellValue) -> &str {
    match cell {
        TableCellValue::Time(value) => value.as_str(),
        other => panic!("expected time cell, got {other:?}"),
    }
}

fn expect_null(cell: &TableCellValue) {
    assert_eq!(
        cell,
        &TableCellValue::Null,
        "expected SQL NULL, got {cell:?}"
    );
}

fn expect_floating_near(cell: &TableCellValue, expected: f64) {
    match cell {
        TableCellValue::FloatingPoint(value) => assert!(
            (value - expected).abs() < f64::EPSILON * 8.0,
            "expected floating point near {expected}, got {value}"
        ),
        other => panic!("expected floating point cell, got {other:?}"),
    }
}

fn cell_in<'a>(page: &'a TablePage, row_index: usize, requested: &str) -> &'a TableCellValue {
    let position = page
        .columns
        .iter()
        .position(|column| column.name == requested)
        .unwrap_or_else(|| panic!("page should contain column {requested}"));
    page.rows
        .get(row_index)
        .unwrap_or_else(|| panic!("page should contain row {row_index}"))
        .get(position)
        .unwrap_or_else(|| panic!("row should contain a cell for {requested}"))
}

fn page_ids(page: &TablePage) -> Vec<u64> {
    page.rows
        .iter()
        .map(|row| expect_unsigned(&row[0]))
        .collect()
}

fn page_signed_ids(page: &TablePage) -> Vec<i64> {
    page.rows.iter().map(|row| expect_signed(&row[0])).collect()
}

fn wide_score(n: u64) -> Option<u64> {
    if n % 7 == 0 {
        None
    } else {
        Some((n * 13) % 1000)
    }
}

fn expected_ids_matching(predicate: impl Fn(u64) -> bool) -> Vec<u64> {
    (1..=60).filter(|n| predicate(*n)).collect()
}

fn column_named<'a>(columns: &'a [ColumnDescription], name: &str) -> &'a ColumnDescription {
    columns
        .iter()
        .find(|column| column.name == name)
        .unwrap_or_else(|| panic!("column {name} should exist"))
}

/// Full kitchen browse sorted ascending. The zero-date row loads today only
/// because sqlx masks those values as NULL before the connector sees them;
/// see `zero_date_row_loads_but_masks_dates_as_null`.
async fn kitchen_page(explorer: &MySqlExplorer) -> TablePage {
    let mut request = browse(25);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    explorer
        .fetch_page(FIXTURE_DB, "types_kitchen", &request)
        .await
        .expect("full types_kitchen browse")
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn connect_succeeds_with_valid_config() {
    let _explorer = live_explorer().await;
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn connect_opens_exactly_one_warm_connection() {
    let explorer = live_explorer().await;

    assert_eq!(explorer.open_connection_count(), 1);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn connect_wrong_password_returns_categorized_error() {
    let bad_config = config_with(
        AccessMode::ReadOnly,
        TlsMode::Disabled,
        "definitely-not-the-password",
    );
    let error = MySqlExplorer::connect(&bad_config)
        .await
        .err()
        .expect("wrong credentials must fail cleanly instead of panicking");
    assert_eq!(
        error,
        ConnectorError::DatabaseOperation {
            operation: "connect"
        }
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn connect_tls_required_negotiates_cleanly_against_harness_server() {
    // MySQL's own REQUIRED semantics enforce encryption without verifying
    // identity, so the harness's self-signed certificate still completes a
    // real handshake here.
    let tls_config = config_with(AccessMode::ReadOnly, TlsMode::Required, &password());
    let explorer = MySqlExplorer::connect(&tls_config)
        .await
        .expect("TLS-required handshake must succeed against this TLS-capable server");
    explorer
        .test_connection()
        .await
        .expect("TLS round trip must succeed");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn test_connection_round_trip_succeeds() {
    live_explorer()
        .await
        .test_connection()
        .await
        .expect("SELECT 1 round trip");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn list_databases_contains_fixture_databases_sorted() {
    let explorer = live_explorer().await;
    let page = explorer
        .list_databases(None, 100)
        .await
        .expect("catalog listing");
    assert!(!page.has_more);
    let names: Vec<&str> = page.items.iter().map(|name| name.0.as_str()).collect();
    assert!(
        names.windows(2).all(|pair| pair[0] <= pair[1]),
        "databases must arrive sorted, got {names:?}"
    );
    assert!(
        names.contains(&FIXTURE_DB),
        "missing fixture db in {names:?}"
    );
    assert!(names.contains(&EXTRA_DB), "missing extra db in {names:?}");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn list_databases_filter_limit_and_has_more_are_exact() {
    let explorer = live_explorer().await;

    let filtered = explorer
        .list_databases(Some("dbms_it"), 100)
        .await
        .expect("fragment listing");
    let names: Vec<&str> = filtered.items.iter().map(|name| name.0.as_str()).collect();
    assert_eq!(names, [FIXTURE_DB, EXTRA_DB]);
    assert!(!filtered.has_more);

    let limited = explorer
        .list_databases(None, 1)
        .await
        .expect("limited listing");
    assert_eq!(limited.items.len(), 1);
    assert!(limited.has_more, "one remaining schema must flip has_more");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn resolve_database_hit_miss_and_case_sensitivity() {
    let explorer = live_explorer().await;

    let hit = explorer
        .resolve_database(FIXTURE_DB)
        .await
        .expect("resolve hit");
    assert_eq!(hit.map(|name| name.0), Some(FIXTURE_DB.to_owned()));

    let miss = explorer
        .resolve_database("no_such_db_here")
        .await
        .expect("resolve miss stays Ok");
    assert_eq!(miss, None);

    // This Linux server compares schema names case-sensitively
    // (lower_case_table_names=0), so other casings resolve to nothing rather
    // than silently aliasing the fixture database.
    let uppercased = explorer
        .resolve_database("MYDBMS_IT")
        .await
        .expect("resolve uppercase stays Ok");
    assert_eq!(uppercased, None);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn list_tables_returns_sorted_base_tables_only() {
    const SEEDED_BASE_TABLES: [&str; 13] = [
        "background_workflow",
        "composite_pk",
        "created_ts",
        "dup_keys",
        "event_time_ts",
        "export_heavy",
        "giant_cells",
        "no_pk",
        "stats_kitchen",
        "types_kitchen",
        "unindexed_created_ts",
        "weird names",
        "wide_rows",
    ];

    let explorer = live_explorer().await;
    let tables = explorer
        .list_tables(FIXTURE_DB)
        .await
        .expect("table catalog");
    assert!(!tables.has_more);
    let names: Vec<&str> = tables.items.iter().map(|name| name.0.as_str()).collect();

    // Other live tests create snapshot-export fixtures and can leak one when
    // they fail, so assert the exact seeded subset rather than the whole catalog.
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the base-table catalog must be sorted");
    assert!(
        !names.contains(&"active_types"),
        "BASE TABLE catalog only: the active_types view must be excluded"
    );
    let seeded: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| SEEDED_BASE_TABLES.contains(name))
        .collect();
    assert_eq!(
        seeded, SEEDED_BASE_TABLES,
        "every seeded BASE TABLE must be present and sorted"
    );

    let extra = explorer.list_tables(EXTRA_DB).await.expect("extra catalog");
    let extra_names: Vec<&str> = extra.items.iter().map(|name| name.0.as_str()).collect();
    assert_eq!(extra_names, ["lonely"]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn describe_types_kitchen_reports_seed_schema() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "types_kitchen")
        .await
        .expect("describe types_kitchen");

    let expected: [(&str, &str, bool, bool); 20] = [
        ("id", "bigint unsigned", false, true),
        ("flag", "tinyint(1)", false, false),
        ("small_int", "smallint", true, false),
        ("regular_int", "int", true, false),
        ("big_int", "bigint", true, false),
        ("huge_unsigned", "bigint unsigned", true, false),
        ("ratio", "double", true, false),
        ("price", "decimal(20,4)", true, false),
        ("short_text", "varchar(64)", true, false),
        ("long_text", "text", true, false),
        ("payload", "varbinary(255)", true, false),
        ("blob_data", "blob", true, false),
        ("doc", "json", true, false),
        ("only_date", "date", true, false),
        ("created_at", "datetime", true, false),
        ("precise_at", "datetime(6)", true, false),
        ("updated_ts", "timestamp", true, false),
        ("duration", "time", true, false),
        ("status", "enum('active','archived','deleted')", true, false),
        ("tags", "set('alpha','beta','gamma')", true, false),
    ];
    assert_eq!(columns.len(), expected.len());
    for (column, (name, data_type, nullable, auto_increment)) in columns.iter().zip(expected) {
        assert_eq!(column.name, name, "ordinal position drift at {name}");
        assert_eq!(column.data_type.to_ascii_lowercase(), data_type);
        assert_eq!(column.nullable, nullable, "nullability for {name}");
        assert_eq!(
            column.is_auto_increment, auto_increment,
            "auto-increment flag for {name}"
        );
        assert_eq!(column.column_key, if name == "id" { "PRI" } else { "" });
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn describe_composite_pk_reports_ordered_primary_key() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "composite_pk")
        .await
        .expect("describe composite_pk");

    let pri_columns: Vec<&str> = columns
        .iter()
        .filter(|column| column.column_key == "PRI")
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(
        pri_columns,
        ["tenant_id", "external_id"],
        "both PRI columns must appear in declared key order"
    );
    assert_eq!(columns[0].data_type.to_ascii_lowercase(), "int");
    assert_eq!(columns[1].data_type.to_ascii_lowercase(), "varchar(32)");
    assert!(columns.iter().all(|column| !column.is_auto_increment));
    assert!(column_named(&columns, "note").nullable);
    assert!(column_named(&columns, "score").nullable);
    assert!(!column_named(&columns, "tenant_id").nullable);
}

/// `ANALYZE TABLE` runs out-of-band through its own pool: the explorer trait
/// deliberately has no DDL path, and `InnoDB` leaves CARDINALITY NULL until the
/// first analysis.
async fn analyze_table(database: &str, table: &str) {
    let username = env_or("MYSQL_TEST_USERNAME", "root");
    let password = password();
    let host = env_or("MYSQL_TEST_HOST", "127.0.0.1");
    let options = sqlx::mysql::MySqlConnectOptions::new()
        .host(&host)
        .port(test_port())
        .username(&username)
        .password(&password)
        .ssl_mode(sqlx::mysql::MySqlSslMode::Disabled);
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("analysis pool connects");
    let statement = format!("ANALYZE TABLE `{database}`.`{table}`");
    sqlx::query(&statement)
        .execute(&pool)
        .await
        .expect("analyze table succeeds");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn table_overview_reports_rich_statistics_and_index_cardinality() {
    let explorer = live_explorer().await;
    analyze_table(FIXTURE_DB, "stats_kitchen").await;

    let overview = explorer
        .table_overview(FIXTURE_DB, "stats_kitchen")
        .await
        .expect("overview snapshot");

    let stats = &overview.stats;
    assert_eq!(stats.engine.as_deref(), Some("InnoDB"));
    assert_eq!(stats.collation.as_deref(), Some("utf8mb4_0900_ai_ci"));
    assert_eq!(stats.charset.as_deref(), Some("utf8mb4"));
    assert_eq!(stats.row_format.as_deref(), Some("Dynamic"));
    assert!(
        stats.estimated_rows.unwrap_or(0) > 0,
        "seeded rows must produce a positive estimate, got {:?}",
        stats.estimated_rows
    );
    for (field, value) in [
        ("data_length", stats.data_length),
        ("index_length", stats.index_length),
        ("data_free", stats.data_free),
        ("avg_row_length", stats.avg_row_length),
        ("auto_increment_next", stats.auto_increment_next),
    ] {
        assert!(value.is_some(), "{field} must be reported, got {value:?}");
    }
    assert!(stats.auto_increment_next.unwrap_or(0) > 1);

    let find = |name: &str| {
        overview
            .indexes
            .iter()
            .find(|index| index.name == name)
            .unwrap_or_else(|| panic!("missing index {name} in {:?}", overview.indexes))
    };
    assert_eq!(overview.indexes.len(), 4);
    let primary = find("PRIMARY");
    assert!(primary.is_primary && primary.is_unique);
    assert_eq!(primary.columns, ["id"]);
    let unique = find("uk_stats_email");
    assert!(unique.is_unique && !unique.is_primary);
    assert_eq!(unique.columns, ["email"]);
    let plain = find("idx_stats_grp");
    assert!(!plain.is_unique && !plain.is_primary);
    assert_eq!(plain.columns, ["grp"]);
    let composite = find("idx_stats_grp_email");
    assert!(!composite.is_unique && !composite.is_primary);
    assert_eq!(composite.columns, ["grp", "email"]);
    for index in &overview.indexes {
        assert_eq!(index.index_type, "BTREE", "index type for {}", index.name);
        assert!(
            index.cardinality.is_some(),
            "analyzed index {} must report cardinality",
            index.name
        );
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn fetch_page_paths_return_identical_pages() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "wide_rows")
        .await
        .expect("describe wide_rows");

    let mut request = browse(25);
    request.offset = 25;
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    request.filters = vec![filter("grp", FilterOperator::Equal, Some("1"))];

    let fresh = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &request)
        .await
        .expect("fresh-metadata fetch path");
    let cached = explorer
        .fetch_page_with_columns(FIXTURE_DB, "wide_rows", &columns, &request)
        .await
        .expect("cached-columns fetch path");

    assert_eq!(fresh.columns, cached.columns);
    assert_eq!(fresh.rows, cached.rows);
    assert_eq!(fresh.offset, cached.offset);
    assert_eq!(fresh.page_size, cached.page_size);
    assert_eq!(fresh.has_more, cached.has_more);
    assert_eq!(fresh.effective_sort, cached.effective_sort);
    assert_eq!(fresh.metrics.metadata_query_count, 1);
    assert_eq!(cached.metrics.metadata_query_count, 0);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn ordered_filters_on_grp_match_sql_semantics() {
    let explorer = live_explorer().await;
    let cases = [
        (
            FilterOperator::Equal,
            "1",
            expected_ids_matching(|n| n % 3 == 1),
        ),
        (
            FilterOperator::NotEqual,
            "1",
            expected_ids_matching(|n| n % 3 != 1),
        ),
        (
            FilterOperator::GreaterOrEqual,
            "2",
            expected_ids_matching(|n| n % 3 >= 2),
        ),
        (
            FilterOperator::LessThan,
            "1",
            expected_ids_matching(|n| n % 3 < 1),
        ),
    ];
    for (operator, value, expected_ids) in cases {
        let mut request = browse(100);
        request.sort = Some(table_sort("id", SortDirection::Ascending));
        request.filters = vec![filter("grp", operator, Some(value))];
        let page = explorer
            .fetch_page(FIXTURE_DB, "wide_rows", &request)
            .await
            .unwrap_or_else(|error| panic!("{operator:?} filter must run natively: {error}"));
        assert_eq!(page_ids(&page), expected_ids, "{operator:?} {value}");
        assert!(!page.has_more, "{operator:?} result must fit one page");
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn contains_filter_matches_literal_substring() {
    let explorer = live_explorer().await;
    let mut request = browse(100);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    request.filters = vec![filter("name", FilterOperator::Contains, Some("row-01"))];

    let page = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &request)
        .await
        .expect("contains filter must run");
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| (10..=19).contains(&n))
    );
    assert!(!page.has_more);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
#[allow(clippy::too_many_lines)]
async fn advanced_text_range_bool_empty_filters_match_mysql_semantics() {
    let explorer = live_explorer().await;

    let page = wide_page(
        &explorer,
        vec![filter("name", FilterOperator::StartsWith, Some("row-01"))],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| (10..=19).contains(&n))
    );

    let page = wide_page(
        &explorer,
        vec![filter(
            "name",
            FilterOperator::DoesNotContain,
            Some("row-01"),
        )],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| !(10..=19).contains(&n))
    );

    let page = wide_page(
        &explorer,
        vec![filter("name", FilterOperator::EndsWith, Some("5"))],
    )
    .await;
    assert_eq!(page_ids(&page), expected_ids_matching(|n| n % 10 == 5));

    let page = wide_page(
        &explorer,
        vec![filter(
            "name",
            FilterOperator::MatchesRegex,
            Some("row-01[0-9]"),
        )],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| (10..=19).contains(&n))
    );

    let page = wide_page(
        &explorer,
        vec![filter2(
            "id",
            FilterOperator::Between,
            Some("10"),
            Some("20"),
        )],
    )
    .await;
    assert_eq!(page_ids(&page), (10..=20).collect::<Vec<_>>());

    let page = wide_page(
        &explorer,
        vec![filter2(
            "id",
            FilterOperator::NotBetween,
            Some("10"),
            Some("20"),
        )],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| !(10..=20).contains(&n))
    );

    for spelling in [
        "10, 11, 12",
        "(10, 11, 12)",
        "(10,11,12)",
        "('10', '11', '12')",
    ] {
        let page = wide_page(
            &explorer,
            vec![filter("id", FilterOperator::In, Some(spelling))],
        )
        .await;
        assert_eq!(page_ids(&page), vec![10, 11, 12], "spelling {spelling:?}");
    }

    let page = wide_page(
        &explorer,
        vec![filter("id", FilterOperator::NotIn, Some("(10, 11, 12)"))],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| ![10, 11, 12].contains(&n))
    );

    let mut kitchen = browse(25);
    kitchen.sort = Some(table_sort("id", SortDirection::Ascending));
    kitchen.filters = vec![filter("flag", FilterOperator::IsTrue, None)];
    let page = explorer
        .fetch_page(FIXTURE_DB, "types_kitchen", &kitchen)
        .await
        .expect("is-true must run");
    assert_eq!(page_ids(&page), [1, 3]);

    kitchen.filters = vec![filter("short_text", FilterOperator::IsEmpty, None)];
    let page = explorer
        .fetch_page(FIXTURE_DB, "types_kitchen", &kitchen)
        .await
        .expect("is-empty must run");
    assert_eq!(page_ids(&page), [3]);

    kitchen.filters = vec![filter("doc", FilterOperator::HasJsonPath, Some("$.kind"))];
    let page = explorer
        .fetch_page(FIXTURE_DB, "types_kitchen", &kitchen)
        .await
        .expect("json path must run");
    assert_eq!(page_ids(&page), [1]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn null_and_combined_filters_use_and_semantics() {
    let explorer = live_explorer().await;

    let mut null_score = browse(100);
    null_score.sort = Some(table_sort("id", SortDirection::Ascending));
    null_score.filters = vec![filter("score", FilterOperator::IsNull, None)];
    let page = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &null_score)
        .await
        .expect("is-null filter must run");
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| n % 7 == 0),
        "score IS NULL matches exactly the multiples of seven"
    );

    let mut not_null_score = browse(100);
    not_null_score.sort = Some(table_sort("id", SortDirection::Ascending));
    not_null_score.filters = vec![filter("score", FilterOperator::IsNotNull, None)];
    let page = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &not_null_score)
        .await
        .expect("is-not-null filter must run");
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| n % 7 != 0),
        "score IS NOT NULL matches every other row"
    );

    let mut combined = browse(100);
    combined.sort = Some(table_sort("id", SortDirection::Ascending));
    combined.filters = vec![
        filter("grp", FilterOperator::Equal, Some("0")),
        filter("score", FilterOperator::IsNotNull, None),
    ];
    let page = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &combined)
        .await
        .expect("two enabled filters must combine");
    assert_eq!(
        page_ids(&page),
        expected_ids_matching(|n| n % 3 == 0 && wide_score(n).is_some()),
        "enabled filters intersect with AND semantics"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn created_ts_default_sort_uses_timestamp_heuristic() {
    let explorer = live_explorer().await;
    let request = browse(25);

    let page = explorer
        .fetch_page(FIXTURE_DB, "created_ts", &request)
        .await
        .expect("default-sort browse must run");
    assert_eq!(
        page.effective_sort,
        Some(table_sort("timecreated", SortDirection::Descending)),
        "with no AI PK and no caller rule, the timestamp-name heuristic picks timecreated DESC"
    );
    assert_eq!(page_signed_ids(&page), [3, 2, 1]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn event_time_default_sort_takes_priority_over_indexed_creation_timestamp() {
    let explorer = live_explorer().await;

    let page = explorer
        .fetch_page(FIXTURE_DB, "event_time_ts", &browse(25))
        .await
        .expect("event_time default-sort browse must run");
    assert_eq!(
        page.effective_sort,
        Some(table_sort("event_time", SortDirection::Descending)),
        "event_time must outrank another indexed timestamp-like column"
    );
    assert_eq!(page_signed_ids(&page), [3, 2, 1]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn created_ts_explicit_sort_overrides_heuristic() {
    let explorer = live_explorer().await;

    let mut by_label = browse(25);
    by_label.sort = Some(table_sort("label", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "created_ts", &by_label)
        .await
        .expect("explicit label sort must run");
    assert_eq!(page.effective_sort, by_label.sort);
    assert_eq!(
        page_signed_ids(&page),
        [2, 3, 1],
        "'middle','newest','oldest' in ascending label order"
    );

    let mut by_time_asc = browse(25);
    by_time_asc.sort = Some(table_sort("timecreated", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "created_ts", &by_time_asc)
        .await
        .expect("ascending time sort must run");
    assert_eq!(page.effective_sort, by_time_asc.sort);
    assert_eq!(page_signed_ids(&page), [1, 2, 3]);

    let mut by_time_desc = browse(25);
    by_time_desc.sort = Some(table_sort("timecreated", SortDirection::Descending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "created_ts", &by_time_desc)
        .await
        .expect("descending time sort must run");
    assert_eq!(page.effective_sort, by_time_desc.sort);
    assert_eq!(page_signed_ids(&page), [3, 2, 1]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn unindexed_timestamp_like_column_skips_default_but_allows_manual_sort() {
    let explorer = live_explorer().await;

    let page = explorer
        .fetch_page(FIXTURE_DB, "unindexed_created_ts", &browse(25))
        .await
        .expect("unindexed timestamp browse must run");
    assert_eq!(
        page.effective_sort, None,
        "an unindexed timestamp-like column must not become an implicit sort"
    );

    let mut manually_sorted = browse(25);
    manually_sorted.sort = Some(table_sort("time_created", SortDirection::Descending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "unindexed_created_ts", &manually_sorted)
        .await
        .expect("manual timestamp sort must run");
    assert_eq!(page.effective_sort, manually_sorted.sort);
    assert_eq!(page_signed_ids(&page), [3, 2, 1]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn sort_on_unknown_column_is_rejected_before_sql() {
    let explorer = live_explorer().await;
    let mut request = browse(25);
    request.sort = Some(table_sort("not_a_column", SortDirection::Ascending));

    let error = explorer
        .fetch_page(FIXTURE_DB, "created_ts", &request)
        .await
        .expect_err("unknown sort column must never reach the database");
    assert_eq!(error, ConnectorError::InvalidIdentifier { kind: "column" });
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn wide_rows_pagination_windows_and_beyond_end() {
    let explorer = live_explorer().await;

    let first = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &wide_request(0, 25))
        .await
        .expect("first page");
    assert_eq!(page_ids(&first), (1..=25).collect::<Vec<_>>());
    assert!(first.has_more);

    let last = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &wide_request(50, 25))
        .await
        .expect("last page");
    assert_eq!(last.rows.len(), 10);
    assert_eq!(page_ids(&last), (51..=60).collect::<Vec<_>>());
    assert!(!last.has_more);

    let beyond = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &wide_request(60, 25))
        .await
        .expect("beyond-end page stays a clean empty result");
    assert!(beyond.rows.is_empty());
    assert_eq!(beyond.columns.len(), 4, "columns survive an empty page");
    assert!(!beyond.has_more);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn wide_rows_page_ending_exactly_at_total_has_no_more() {
    let explorer = live_explorer().await;

    let exact_end = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &wide_request(10, 50))
        .await
        .expect("page ending exactly at the final row");
    assert_eq!(exact_end.rows.len(), 50);
    assert_eq!(page_ids(&exact_end), (11..=60).collect::<Vec<_>>());
    assert!(
        !exact_end.has_more,
        "a page ending precisely at the total must not claim more rows"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_single_pk_updates_then_restores() {
    let explorer = live_explorer().await;
    let identity = vec![pk("id", "2")];

    let rename = CellUpdateRequest {
        target_column: "name".to_owned(),
        primary_key_values: identity.clone(),
        new_value: Some("renamed-during-integration-run".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "background_workflow", &rename)
        .await
        .expect("single-pk update must apply");
    let renamed = explorer
        .read_cell(
            FIXTURE_DB,
            "background_workflow",
            &CellReadRequest {
                target_column: "name".to_owned(),
                primary_key_values: identity.clone(),
            },
        )
        .await
        .expect("read after rename")
        .expect("renamed row must exist");
    assert_eq!(renamed, "renamed-during-integration-run");

    let restore = CellUpdateRequest {
        target_column: "name".to_owned(),
        primary_key_values: identity,
        new_value: Some("other".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "background_workflow", &restore)
        .await
        .expect("restore must apply");
    let restored = explorer
        .read_cell(
            FIXTURE_DB,
            "background_workflow",
            &CellReadRequest {
                target_column: "name".to_owned(),
                primary_key_values: vec![pk("id", "2")],
            },
        )
        .await
        .expect("read after restore")
        .expect("restored row must exist");
    assert_eq!(restored, "other");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_composite_pk_ordered_identity_updates_note() {
    let explorer = live_explorer().await;
    let identity = vec![pk("tenant_id", "1"), pk("external_id", "alpha")];

    let edit = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity.clone(),
        new_value: Some("updated-by-composite-identity-test".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "composite_pk", &edit)
        .await
        .expect("ordered composite identity must address exactly one row");
    let edited = explorer
        .read_cell(
            FIXTURE_DB,
            "composite_pk",
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: identity.clone(),
            },
        )
        .await
        .expect("read after edit")
        .expect("edited row must exist");
    assert_eq!(edited, "updated-by-composite-identity-test");

    let restore = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity,
        new_value: Some("first tenant row".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "composite_pk", &restore)
        .await
        .expect("restore must apply");
    let restored = explorer
        .read_cell(
            FIXTURE_DB,
            "composite_pk",
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: vec![pk("tenant_id", "1"), pk("external_id", "alpha")],
            },
        )
        .await
        .expect("read after restore")
        .expect("restored row must exist");
    assert_eq!(restored, "first tenant row");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_writes_sql_null() {
    let explorer = live_explorer().await;
    let identity = vec![pk("tenant_id", "2"), pk("external_id", "omega")];
    let read_note = CellReadRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity.clone(),
    };

    let before = explorer
        .read_cell(FIXTURE_DB, "composite_pk", &read_note)
        .await
        .expect("read before null-out")
        .expect("seeded note must exist");
    assert_eq!(before, "last");

    let clear = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity.clone(),
        new_value: None,
    };
    explorer
        .update_cell(FIXTURE_DB, "composite_pk", &clear)
        .await
        .expect("None must write SQL NULL");
    let cleared = explorer
        .read_cell(FIXTURE_DB, "composite_pk", &read_note)
        .await
        .expect("read after null-out");
    assert_eq!(
        cleared, None,
        "SQL NULL surfaces as Ok(None) like a missing row"
    );

    let restore = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity,
        new_value: Some("last".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "composite_pk", &restore)
        .await
        .expect("restore must apply");
    let restored = explorer
        .read_cell(FIXTURE_DB, "composite_pk", &read_note)
        .await
        .expect("read after restore")
        .expect("restored note must exist");
    assert_eq!(restored, "last");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_only_mode_rejects_updates_without_data_change() {
    let readonly_config = config_with(AccessMode::ReadOnly, TlsMode::Disabled, &password());
    let readonly = MySqlExplorer::connect(&readonly_config)
        .await
        .expect("read-only profile connects");
    let attempt = CellUpdateRequest {
        target_column: "note".to_owned(),
        // A row no other test mutates, so the unchanged-data proof below
        // stays valid even with tests running in parallel.
        primary_key_values: vec![pk("tenant_id", "2"), pk("external_id", "alpha")],
        new_value: Some("this-write-must-never-land".to_owned()),
    };

    let error = readonly
        .update_cell(FIXTURE_DB, "composite_pk", &attempt)
        .await
        .expect_err("client-side policy must reject writes up front");
    assert_eq!(error, ConnectorError::ReadOnly);

    let explorer = live_explorer().await;
    let untouched = explorer
        .read_cell(
            FIXTURE_DB,
            "composite_pk",
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: vec![pk("tenant_id", "2"), pk("external_id", "alpha")],
            },
        )
        .await
        .expect("verification read")
        .expect("rejected update must leave data unchanged");
    assert_eq!(untouched, "second tenant");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_rejects_bad_identities_and_targets() {
    let explorer = live_explorer().await;

    let missing_column = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: vec![pk("tenant_id", "1")],
        new_value: Some("partial identity".to_owned()),
    };
    assert_eq!(
        explorer
            .update_cell(FIXTURE_DB, "composite_pk", &missing_column)
            .await
            .expect_err("incomplete PK shape must be rejected"),
        ConnectorError::InvalidCellUpdate
    );

    let reordered = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: vec![pk("external_id", "alpha"), pk("tenant_id", "1")],
        new_value: Some("reordered identity".to_owned()),
    };
    assert_eq!(
        explorer
            .update_cell(FIXTURE_DB, "composite_pk", &reordered)
            .await
            .expect_err("PK column order is part of the identity"),
        ConnectorError::InvalidCellUpdate
    );

    let unknown_target = CellUpdateRequest {
        target_column: "notes".to_owned(),
        primary_key_values: vec![pk("tenant_id", "1"), pk("external_id", "alpha")],
        new_value: Some("typo target".to_owned()),
    };
    assert_eq!(
        explorer
            .update_cell(FIXTURE_DB, "composite_pk", &unknown_target)
            .await
            .expect_err("nonexistent target column must be rejected"),
        ConnectorError::InvalidIdentifier { kind: "column" }
    );

    let keyless = CellUpdateRequest {
        target_column: "value".to_owned(),
        primary_key_values: vec![pk("label", "one")],
        new_value: Some("9".to_owned()),
    };
    assert_eq!(
        explorer
            .update_cell(FIXTURE_DB, "no_pk", &keyless)
            .await
            .expect_err("tables without a primary key have no updatable identity"),
        ConnectorError::TableHasNoPrimaryKey
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_cell_returns_full_long_text_or_none() {
    let explorer = live_explorer().await;

    let long_text = explorer
        .read_cell(
            FIXTURE_DB,
            "types_kitchen",
            &CellReadRequest {
                target_column: "long_text".to_owned(),
                primary_key_values: vec![pk("id", "1")],
            },
        )
        .await
        .expect("cell read")
        .expect("row must exist");
    assert_eq!(
        long_text.chars().count(),
        1_205,
        "focused reads bypass the 1024-character preview bound entirely"
    );
    assert!(long_text.starts_with("HEAD-"));
    assert!(long_text.ends_with("abcdefghij"));

    let missing = explorer
        .read_cell(
            FIXTURE_DB,
            "types_kitchen",
            &CellReadRequest {
                target_column: "long_text".to_owned(),
                primary_key_values: vec![pk("id", "424242")],
            },
        )
        .await
        .expect("missing-row read stays Ok");
    assert_eq!(missing, None);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn binary_cells_decode_to_bytes_values() {
    let explorer = live_explorer().await;
    let page = kitchen_page(&explorer).await;

    let (payload, payload_truncated) = expect_bytes(cell_in(&page, 0, "payload"));
    assert_eq!(payload, &[0x00, 0xFF, 0x10][..]);
    assert!(!payload_truncated);

    let (blob, blob_truncated) = expect_bytes(cell_in(&page, 0, "blob_data"));
    assert_eq!(blob, &[0xDE, 0xAD, 0xBE, 0xEF][..]);
    assert!(!blob_truncated);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn create_table_sql_returns_table_and_view_definitions() {
    let explorer = live_explorer().await;

    let sql = explorer
        .create_table_sql(FIXTURE_DB, "types_kitchen")
        .await
        .expect("server CREATE TABLE definition");
    assert!(sql.contains("CREATE TABLE"), "got: {sql}");
    assert!(sql.contains("ENGINE=InnoDB"), "got: {sql}");
    assert!(sql.contains("PRIMARY KEY"), "got: {sql}");
    assert!(sql.len() <= 1024 * 1024, "definition must stay bounded");

    let view_sql = explorer
        .create_table_sql(FIXTURE_DB, "active_types")
        .await
        .expect("server view definition");
    assert!(view_sql.contains("VIEW"), "got: {view_sql}");
    assert!(view_sql.contains("`active_types`"), "got: {view_sql}");
    assert!(
        view_sql.len() <= 1024 * 1024,
        "definition must stay bounded"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_row_limit_caps_decoding_without_sql_limit() {
    let explorer = live_explorer().await;
    let request = QueryRequest {
        sql: "SELECT id, grp, name FROM wide_rows".to_owned(),
        row_limit: 10,
    };

    let page = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("bounded ad-hoc query");
    assert_eq!(page.rows.len(), 10);
    assert!(
        page.has_more,
        "the stream cap must stop at limit+1 rows even though the SQL has none"
    );
    let column_names: Vec<&str> = page
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(column_names, ["id", "grp", "name"]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_zero_rows_still_report_columns() {
    let explorer = live_explorer().await;
    let request = QueryRequest {
        sql: "SELECT id, grp FROM wide_rows WHERE 1 = 0".to_owned(),
        row_limit: 10,
    };

    let page = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("zero-row query");
    assert!(page.rows.is_empty());
    assert!(!page.has_more);
    let column_names: Vec<&str> = page
        .columns
        .iter()
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(column_names, ["id", "grp"]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_runs_writes_and_reports_status_pages() {
    let explorer = live_explorer().await;

    // DDL runs in a scratch database, never FIXTURE_DB: parallel catalog
    // tests assert that database's exact table list. The scratch name
    // deliberately avoids the "dbms_it" fragment other tests filter on.
    _ = run_query(&explorer, &format!("DROP DATABASE IF EXISTS {PROBE_DB}")).await;
    // The affected count for database DDL is server-defined (one for
    // CREATE), so only the OK prefix is asserted here; row counts are
    // pinned on table DML below.
    assert!(
        status_text(&run_query(&explorer, &format!("CREATE DATABASE {PROBE_DB}")).await)
            .starts_with("OK, "),
        "DDL reports a status page"
    );
    let table = format!("{PROBE_DB}.t");
    assert!(
        status_text(
            &run_query(
                &explorer,
                &format!("CREATE TABLE {table} (id INT PRIMARY KEY, v VARCHAR(12))")
            )
            .await
        )
        .starts_with("OK, 0 rows affected ("),
        "DDL reports a zero-row status page"
    );
    assert!(
        status_text(
            &run_query(
                &explorer,
                &format!("INSERT INTO {table} VALUES (1, 'a'), (2, 'b')")
            )
            .await
        )
        .starts_with("OK, 2 rows affected ("),
        "multi-row inserts report both rows"
    );
    assert!(
        status_text(
            &run_query(
                &explorer,
                &format!("UPDATE {table} SET v = 'c' WHERE id = 1")
            )
            .await
        )
        .starts_with("OK, 1 row affected ("),
        "single-row writes use the singular"
    );
    let selected = run_query(&explorer, &format!("SELECT v FROM {table} WHERE id = 1")).await;
    assert_eq!(selected.rows.len(), 1, "reads still return row pages");
    assert!(
        status_text(&run_query(&explorer, &format!("DROP TABLE {table}")).await)
            .starts_with("OK, 0 rows affected ("),
        "cleanup reports a status page"
    );
    assert!(
        status_text(&run_query(&explorer, &format!("DROP DATABASE {PROBE_DB}")).await)
            .starts_with("OK, "),
        "the scratch database is removed"
    );

    let semicolon = QueryRequest {
        sql: "SELECT id FROM wide_rows WHERE name = 'row-;001' OR name = 'row-001'".to_owned(),
        row_limit: 10,
    };
    let page = explorer
        .execute_query(FIXTURE_DB, &semicolon)
        .await
        .expect("a semicolon inside a quoted string must not split statements");
    assert_eq!(page.rows.len(), 1);
    assert_eq!(expect_unsigned(&page.rows[0][0]), 1);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn hostile_contains_values_bind_literally() {
    let explorer = live_explorer().await;

    for hostile in ["' OR '1'='1", "`wide_rows`", "'; DROP TABLE wide_rows; --"] {
        let mut request = browse(100);
        request.sort = Some(table_sort("id", SortDirection::Ascending));
        request.filters = vec![filter("name", FilterOperator::Contains, Some(hostile))];
        let page = explorer
            .fetch_page(FIXTURE_DB, "wide_rows", &request)
            .await
            .expect("hostile payloads bind safely");
        assert!(
            page.rows.is_empty(),
            "literal-only matching means {hostile:?} finds nothing"
        );
    }

    let intact = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &browse(100))
        .await
        .expect("unfiltered count");
    assert_eq!(
        intact.rows.len(),
        60,
        "table contents untouched by hostile probes"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn zero_dates_render_raw_without_failing_page() {
    let explorer = live_explorer().await;
    let mut request = browse(25);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "types_kitchen", &request)
        .await
        .expect("the zero-date row must not fail the page load");
    assert_eq!(page.rows.len(), 4);

    // F-031: binary zero-dates arrive with a leading zero length byte, which
    // sqlx-mysql's `is_null` masks as SQL NULL. The connector now reads the raw
    // bytes and renders the canonical text; a genuine NULL (updated_ts) stays
    // Null.
    assert_eq!(expect_date(cell_in(&page, 3, "only_date")), "0000-00-00");
    assert_eq!(
        expect_datetime(cell_in(&page, 3, "created_at")),
        "0000-00-00 00:00:00"
    );

    assert_eq!(expect_decimal(cell_in(&page, 3, "price")), "1.0000");
    let (label, _) = expect_text(cell_in(&page, 3, "short_text"));
    assert_eq!(label, "zero dates");
    expect_null(cell_in(&page, 3, "updated_ts"));
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn kitchen_scalars_decode_exactly() {
    let explorer = live_explorer().await;
    let page = kitchen_page(&explorer).await;
    assert_eq!(page.rows.len(), 4);

    assert_eq!(expect_unsigned(cell_in(&page, 0, "id")), 1);
    assert!(expect_bool(cell_in(&page, 0, "flag")));
    assert_eq!(expect_signed(cell_in(&page, 0, "small_int")), 42);
    assert_eq!(expect_signed(cell_in(&page, 0, "regular_int")), -7);
    assert_eq!(expect_signed(cell_in(&page, 0, "big_int")), i64::MAX);
    assert_eq!(
        expect_unsigned(cell_in(&page, 0, "huge_unsigned")),
        u64::MAX
    );
    expect_floating_near(cell_in(&page, 0, "ratio"), 3.75);
    assert_eq!(
        expect_decimal(cell_in(&page, 0, "price")),
        "1234567890123456.7890"
    );
    let (short_text, truncated) = expect_text(cell_in(&page, 0, "short_text"));
    assert_eq!(short_text, "plain");
    assert!(!truncated);
    let (long_text, truncated) = expect_text(cell_in(&page, 0, "long_text"));
    assert_eq!(
        long_text.chars().count(),
        1_024,
        "TEXT previews bound at 1024"
    );
    assert!(truncated);
    let (doc, doc_truncated) = expect_json(cell_in(&page, 0, "doc"));
    assert!(doc.contains("\"kind\": \"order\""), "got: {doc}");
    assert!(!doc_truncated);
    let (status, _) = expect_text(cell_in(&page, 0, "status"));
    assert_eq!(status, "active");
    let (tags, _) = expect_text(cell_in(&page, 0, "tags"));
    assert_eq!(tags, "alpha,beta");

    let (unicode, truncated) = expect_text(cell_in(&page, 1, "short_text"));
    assert_eq!(unicode, "日本語テキスト 🚀 emoji ✓");
    assert!(!truncated);
    expect_null(cell_in(&page, 1, "long_text"));
    expect_null(cell_in(&page, 1, "payload"));
    let (empty_doc, _) = expect_json(cell_in(&page, 1, "doc"));
    assert_eq!(empty_doc, "[]");
    let (archived, _) = expect_text(cell_in(&page, 1, "status"));
    assert_eq!(archived, "archived");
    let (empty_tags, _) = expect_text(cell_in(&page, 1, "tags"));
    assert_eq!(empty_tags, "");
    assert_eq!(
        expect_unsigned(cell_in(&page, 1, "huge_unsigned")),
        10_000_000_000_000_000_000
    );

    let (deleted, _) = expect_text(cell_in(&page, 2, "status"));
    assert_eq!(deleted, "deleted");
    let (gamma, _) = expect_text(cell_in(&page, 2, "tags"));
    assert_eq!(gamma, "gamma");
    assert_eq!(expect_decimal(cell_in(&page, 2, "price")), "-99.9999");
    let (tail, tail_truncated) = expect_text(cell_in(&page, 2, "long_text"));
    assert!(tail_truncated);
    assert!(tail.starts_with("tail-tail-"));
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn kitchen_temporals_decode_exactly() {
    let explorer = live_explorer().await;
    let page = kitchen_page(&explorer).await;

    assert_eq!(expect_date(cell_in(&page, 0, "only_date")), "2031-02-03");
    assert_eq!(
        expect_datetime(cell_in(&page, 0, "created_at")),
        "2031-02-03 04:05:06"
    );
    assert_eq!(
        expect_datetime(cell_in(&page, 0, "precise_at")),
        "2031-02-03 04:05:06.123456",
        "microsecond precision survives the binary protocol"
    );
    assert_eq!(
        expect_datetime(cell_in(&page, 0, "updated_ts")),
        "2026-01-15 08:30:00"
    );
    assert_eq!(expect_time(cell_in(&page, 0, "duration")), "13:14:15");

    expect_null(cell_in(&page, 1, "only_date"));
    expect_null(cell_in(&page, 1, "created_at"));
    expect_null(cell_in(&page, 1, "precise_at"));
    expect_null(cell_in(&page, 1, "updated_ts"));
    expect_null(cell_in(&page, 1, "duration"));

    assert_eq!(expect_date(cell_in(&page, 2, "only_date")), "2024-12-31");
    assert_eq!(
        expect_datetime(cell_in(&page, 2, "created_at")),
        "2024-06-01 23:59:59"
    );
    assert_eq!(
        expect_datetime(cell_in(&page, 2, "precise_at")),
        "1999-12-31 23:59:59.999999"
    );
    assert_eq!(
        expect_datetime(cell_in(&page, 2, "updated_ts")),
        "2026-05-05 05:05:05"
    );
    // MySqlTime renders hours unpadded (TIME may legally exceed 24h), so
    // midnight surfaces as "0:00:00" rather than MySQL's "00:00:00".
    assert_eq!(expect_time(cell_in(&page, 2, "duration")), "0:00:00");
}

fn kitchen_column_names(page: &TablePage) -> Vec<&str> {
    page.columns
        .iter()
        .map(|column| column.name.as_str())
        .collect()
}

/// Regression pin for the `decode_row` loop rewrite: row id=2 exercises the
/// NULL branches of signed-int, text, bytes, JSON-adjacent, and temporal
/// cells, and every value below is exactly determined by the seed (the JSON
/// `'[]'` is already in canonical form), so the whole ordered vector is
/// asserted at once. Any column reordering or off-by-one fails here.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn kitchen_row_two_decodes_as_exact_ordered_cell_vector() {
    let explorer = live_explorer().await;
    let page = kitchen_page(&explorer).await;

    assert_eq!(
        kitchen_column_names(&page),
        [
            "id",
            "flag",
            "small_int",
            "regular_int",
            "big_int",
            "huge_unsigned",
            "ratio",
            "price",
            "short_text",
            "long_text",
            "payload",
            "blob_data",
            "doc",
            "only_date",
            "created_at",
            "precise_at",
            "updated_ts",
            "duration",
            "status",
            "tags",
        ]
    );

    let expected = vec![
        TableCellValue::UnsignedInteger(2),
        TableCellValue::Boolean(false),
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::SignedInteger(i64::MIN),
        TableCellValue::UnsignedInteger(10_000_000_000_000_000_000),
        TableCellValue::FloatingPoint(-0.5),
        TableCellValue::Decimal("0.0001".to_owned()),
        TableCellValue::Text {
            value: "日本語テキスト 🚀 emoji ✓".to_owned(),
            truncated: false,
        },
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Json {
            value: "[]".to_owned(),
            truncated: false,
        },
        // SQL-NULL temporals: the `decode_temporal_bytes` None branch, also
        // covered field-by-field in `kitchen_temporals_decode_exactly`.
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Null,
        TableCellValue::Text {
            value: "archived".to_owned(),
            truncated: false,
        },
        TableCellValue::Text {
            value: String::new(),
            truncated: false,
        },
    ];
    assert_eq!(page.rows[1], expected);
}

/// Companion to the row-two pin: row id=1 covers the non-NULL int, decimal,
/// bytes, date, and datetime cells. The `doc` cell is excluded from the
/// vector comparison because `MySQL` normalizes JSON key order server-side and
/// the exact normalized string is a server rendering detail, not connector
/// behavior; it is checked separately with `contains`. The surrounding slice
/// comparison is still position-sensitive, so a reordering or off-by-one in
/// the new loop fails on either side of the JSON column.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn kitchen_row_one_pins_ordered_cells_around_json() {
    let explorer = live_explorer().await;
    let page = kitchen_page(&explorer).await;

    let full_long_text = format!("HEAD-{}", "abcdefghij".repeat(120));
    assert_eq!(full_long_text.chars().count(), 1_205);
    let long_head: String = full_long_text.chars().take(1_024).collect();

    let expected = vec![
        TableCellValue::UnsignedInteger(1),
        TableCellValue::Boolean(true),
        TableCellValue::SignedInteger(42),
        TableCellValue::SignedInteger(-7),
        TableCellValue::SignedInteger(i64::MAX),
        TableCellValue::UnsignedInteger(u64::MAX),
        TableCellValue::FloatingPoint(3.75),
        TableCellValue::Decimal("1234567890123456.7890".to_owned()),
        TableCellValue::Text {
            value: "plain".to_owned(),
            truncated: false,
        },
        TableCellValue::Text {
            value: long_head,
            truncated: true,
        },
        TableCellValue::Bytes {
            value: vec![0x00, 0xFF, 0x10],
            truncated: false,
        },
        TableCellValue::Bytes {
            value: vec![0xDE, 0xAD, 0xBE, 0xEF],
            truncated: false,
        },
        TableCellValue::Date("2031-02-03".to_owned()),
        TableCellValue::DateTime("2031-02-03 04:05:06".to_owned()),
        TableCellValue::DateTime("2031-02-03 04:05:06.123456".to_owned()),
        TableCellValue::DateTime("2026-01-15 08:30:00".to_owned()),
        TableCellValue::Time("13:14:15".to_owned()),
        TableCellValue::Text {
            value: "active".to_owned(),
            truncated: false,
        },
        TableCellValue::Text {
            value: "alpha,beta".to_owned(),
            truncated: false,
        },
    ];

    let row = &page.rows[0];
    assert_eq!(row.len(), page.columns.len());
    let doc_position = kitchen_column_names(&page)
        .iter()
        .position(|name| *name == "doc")
        .expect("types_kitchen has a doc column");
    assert_eq!(doc_position, 12);
    assert_eq!(&row[..doc_position], &expected[..doc_position]);
    let (doc, doc_truncated) = expect_json(&row[doc_position]);
    assert!(doc.contains("\"kind\": \"order\""), "got: {doc}");
    assert!(!doc_truncated);
    assert_eq!(&row[doc_position + 1..], &expected[doc_position..]);
}

/// Regression pin for the `decode_query_row_with_kinds` loop rewrite: the
/// same rows decoded through `fetch_page` (`decode_row`) and through an
/// ad-hoc `SELECT` with identical columns in identical order
/// (`decode_query_row_with_kinds`) must produce identical ordered cell
/// vectors. The ad-hoc path has a per-cell fallback chain for unfaithful
/// prepared-statement metadata, but every `types_kitchen` fixture value
/// decodes on the typed attempt, so the fallback must never fire here and
/// both paths agree exactly (result-column metadata such as nullability is
/// intentionally excluded: only names and rows are compared).
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn browse_and_adhoc_paths_agree_on_kitchen_rows() {
    let explorer = live_explorer().await;
    let browsed = kitchen_page(&explorer).await;

    let columns = kitchen_column_names(&browsed).join(", ");
    let request = QueryRequest {
        sql: format!("SELECT {columns} FROM types_kitchen ORDER BY id"),
        row_limit: 25,
    };
    let queried = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("ad-hoc select over the identical kitchen columns");

    assert_eq!(
        kitchen_column_names(&queried),
        kitchen_column_names(&browsed)
    );
    assert_eq!(queried.rows, browsed.rows);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_caps_decoding_on_large_table_without_sql_limit() {
    let explorer = live_explorer().await;
    let sql = "SELECT id, bucket, label, score FROM export_heavy".to_owned();

    for row_limit in [1_u32, 50, MAX_QUERY_ROWS] {
        let request = QueryRequest {
            sql: sql.clone(),
            row_limit,
        };
        let page = explorer
            .execute_query(FIXTURE_DB, &request)
            .await
            .expect("bounded ad-hoc query over 12k rows");
        assert_eq!(
            page.rows.len(),
            usize::try_from(row_limit).expect("row limit fits usize"),
            "decode must stop at exactly {row_limit} rows"
        );
        assert!(
            page.has_more,
            "{row_limit} rows can never exhaust 12,340, so the limit+1 probe must fire"
        );
        assert_eq!(page.offset, 0);
        assert_eq!(page.page_size, row_limit);
        let column_names: Vec<&str> = page
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(column_names, ["id", "bucket", "label", "score"]);
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_zero_row_limit_boundary() {
    let explorer = live_explorer().await;
    let request = QueryRequest {
        sql: "SELECT id FROM export_heavy".to_owned(),
        row_limit: 0,
    };

    let error = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect_err("a zero row limit is rejected before any database work");
    assert_eq!(
        error,
        ConnectorError::BoundExceeded {
            kind: "query row limit",
            maximum: MAX_QUERY_ROWS,
        }
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn fetch_page_pagination_exact_end_over_large_table() {
    let explorer = live_explorer().await;

    let exact_end = explorer
        .fetch_page(FIXTURE_DB, "export_heavy", &wide_request(12_140, 200))
        .await
        .expect("page ending precisely at the final row");
    assert_eq!(exact_end.rows.len(), 200);
    assert_eq!(page_ids(&exact_end), (12_141..=12_340).collect::<Vec<_>>());
    assert!(
        !exact_end.has_more,
        "the exact-end page must not claim a phantom successor"
    );

    for offset in [12_340_u64, 999_999] {
        let beyond = explorer
            .fetch_page(FIXTURE_DB, "export_heavy", &wide_request(offset, 200))
            .await
            .expect("beyond-end pages stay clean empty results");
        assert!(beyond.rows.is_empty(), "offset {offset}");
        assert!(!beyond.has_more);
        let column_names: Vec<&str> = beyond
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(column_names, ["id", "bucket", "label", "score"]);
        assert_eq!(beyond.page_size, 200);
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn fetch_page_first_page_has_more_true() {
    let explorer = live_explorer().await;

    let first = explorer
        .fetch_page(FIXTURE_DB, "export_heavy", &wide_request(0, 25))
        .await
        .expect("first page of the large table");
    assert_eq!(first.rows.len(), 25);
    assert_eq!(page_ids(&first), (1..=25).collect::<Vec<_>>());
    assert!(first.has_more, "25 of 12,340 rows must report more ahead");
    assert_eq!(first.offset, 0);
    assert_eq!(first.page_size, 25);
    assert_eq!(first.effective_sort, wide_request(0, 25).sort);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn describe_export_heavy_reports_seed_schema() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "export_heavy")
        .await
        .expect("describe export_heavy");

    let expected: [(&str, &str, bool, bool); 4] = [
        ("id", "bigint unsigned", false, true),
        ("bucket", "int", false, false),
        ("label", "varchar(32)", false, false),
        ("score", "int", true, false),
    ];
    assert_eq!(columns.len(), expected.len());
    for (column, (name, data_type, nullable, auto_increment)) in columns.iter().zip(expected) {
        assert_eq!(column.name, name, "ordinal position drift at {name}");
        assert_eq!(column.data_type.to_ascii_lowercase(), data_type);
        assert_eq!(column.nullable, nullable, "nullability for {name}");
        assert_eq!(
            column.is_auto_increment, auto_increment,
            "auto-increment flag for {name}"
        );
        assert_eq!(column.column_key, if name == "id" { "PRI" } else { "" });
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_cell_on_large_table_returns_small_value() {
    let explorer = live_explorer().await;

    let label = explorer
        .read_cell(
            FIXTURE_DB,
            "export_heavy",
            &CellReadRequest {
                target_column: "label".to_owned(),
                primary_key_values: vec![pk("id", "1")],
            },
        )
        .await
        .expect("cell read on the large table")
        .expect("seeded row must exist");
    assert_eq!(label, "heavy-00001");

    let missing = explorer
        .read_cell(
            FIXTURE_DB,
            "export_heavy",
            &CellReadRequest {
                target_column: "label".to_owned(),
                primary_key_values: vec![pk("id", "99999999")],
            },
        )
        .await
        .expect("missing-row read stays Ok");
    assert_eq!(missing, None);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn quoted_identifiers_round_trip_every_operation() {
    let explorer = live_explorer().await;

    let tables = explorer
        .list_tables(FIXTURE_DB)
        .await
        .expect("table listing");
    assert!(
        tables.items.iter().any(|table| table.0 == "weird names"),
        "catalog must surface the quoted-identifier table"
    );

    let columns = explorer
        .describe_table(FIXTURE_DB, "weird names")
        .await
        .expect("describe on a spaced table name");
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "order", "group", "select"]);

    let mut request = browse(25);
    request.sort = Some(table_sort("order", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "weird names", &request)
        .await
        .expect("browse with reserved-word sort column");
    let order_idx = names
        .iter()
        .position(|name| *name == "order")
        .expect("order column present");
    let orders: Vec<String> = page
        .rows
        .iter()
        .map(|row| match &row[order_idx] {
            TableCellValue::Text { value, .. } => value.clone(),
            other => panic!("expected text in `order`, got {other:?}"),
        })
        .collect();
    assert_eq!(orders, ["first", "second", "third"]);

    let edit = CellUpdateRequest {
        target_column: "group".to_owned(),
        primary_key_values: vec![pk("id", "2")],
        new_value: Some("42".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "weird names", &edit)
        .await
        .expect("update into reserved-word column");
    let read_back = explorer
        .read_cell(
            FIXTURE_DB,
            "weird names",
            &CellReadRequest {
                target_column: "group".to_owned(),
                primary_key_values: vec![pk("id", "2")],
            },
        )
        .await
        .expect("read back reserved-word cell");
    assert_eq!(read_back.as_deref(), Some("42"));
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn pagination_with_duplicate_sort_keys_yields_each_row_once() {
    let explorer = live_explorer().await;

    let mut seen: Vec<u64> = Vec::new();
    let mut offset = 0u64;
    loop {
        let mut request = browse(25);
        request.offset = offset;
        request.sort = Some(table_sort("grp", SortDirection::Ascending));
        let page = explorer
            .fetch_page(FIXTURE_DB, "dup_keys", &request)
            .await
            .expect("tied-sort page");
        let id_idx = page
            .columns
            .iter()
            .position(|column| column.name == "id")
            .expect("id column");
        for row in &page.rows {
            seen.push(expect_unsigned(&row[id_idx]));
        }
        if !page.has_more {
            break;
        }
        offset += u64::from(page.page_size);
    }

    assert_eq!(seen.len(), 48, "every row must be visited exactly once");
    let unique: std::collections::HashSet<u64> = seen.iter().copied().collect();
    assert_eq!(unique.len(), seen.len(), "no row may repeat across pages");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_value_torture_round_trips_through_sql() {
    let explorer = live_explorer().await;
    let nasty = "O'Brien said \"hi\" \\ backslash\ttab\nnewline 日本語🎉";

    let edit = CellUpdateRequest {
        target_column: "select".to_owned(),
        primary_key_values: vec![pk("id", "1")],
        new_value: Some(nasty.to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "weird names", &edit)
        .await
        .expect("hostile value update");

    let read_back = explorer
        .read_cell(
            FIXTURE_DB,
            "weird names",
            &CellReadRequest {
                target_column: "select".to_owned(),
                primary_key_values: vec![pk("id", "1")],
            },
        )
        .await
        .expect("hostile read");
    assert_eq!(read_back.as_deref(), Some(nasty));

    let restore = CellUpdateRequest {
        target_column: "select".to_owned(),
        primary_key_values: vec![pk("id", "1")],
        new_value: Some("plain".to_owned()),
    };
    explorer
        .update_cell(FIXTURE_DB, "weird names", &restore)
        .await
        .expect("restore torture seed value");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn null_and_empty_string_stay_distinct_in_cells_and_filters() {
    let explorer = live_explorer().await;

    let mut request = browse(25);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "weird names", &request)
        .await
        .expect("null/empty browse");
    let select_idx = page
        .columns
        .iter()
        .position(|column| column.name == "select")
        .expect("select column");
    match (&page.rows[1][select_idx], &page.rows[2][select_idx]) {
        (TableCellValue::Null, TableCellValue::Text { value, .. }) => {
            assert_eq!(value, "", "row 3 must be empty string, not null");
        }
        _ => panic!("rows 2 and 3 must be NULL then '' respectively"),
    }

    let empty_only = explorer
        .fetch_page(
            FIXTURE_DB,
            "weird names",
            &TableBrowseRequest {
                filters: vec![filter("select", FilterOperator::Equal, Some(""))],
                ..request.clone()
            },
        )
        .await
        .expect("empty-string equality filter");
    assert_eq!(empty_only.rows.len(), 1, "only '' matches = ''");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn filter_coercion_matches_live_mysql_semantics() {
    let explorer = live_explorer().await;

    let numeric_string = explorer
        .fetch_page(
            FIXTURE_DB,
            "wide_rows",
            &TableBrowseRequest {
                filters: vec![filter("grp", FilterOperator::Equal, Some("0"))],
                ..browse(25)
            },
        )
        .await
        .expect("numeric string against int column");
    assert_eq!(numeric_string.rows.len(), 20, "'0' coerces to 0 in MySQL");

    let date_window = explorer
        .fetch_page(
            FIXTURE_DB,
            "created_ts",
            &TableBrowseRequest {
                filters: vec![filter(
                    "timecreated",
                    FilterOperator::GreaterOrEqual,
                    Some("2023-01-01"),
                )],
                ..browse(25)
            },
        )
        .await
        .expect("date-string against datetime column");
    assert_eq!(
        page_signed_ids(&date_window),
        [3],
        "only the 2030 row survives the >= 2023 window"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_join_duplicate_column_names_decode() {
    let explorer = live_explorer().await;
    let request = QueryRequest {
        sql: "SELECT a.id, b.id FROM wide_rows a JOIN wide_rows b ON b.id = a.id WHERE a.id <= 3"
            .to_owned(),
        row_limit: 10,
    };

    let result = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("self-join with duplicate output labels");
    let names: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "id"], "duplicate labels must be preserved");
    assert_eq!(result.rows.len(), 3);
    for row in &result.rows {
        assert_eq!(expect_unsigned(&row[0]), expect_unsigned(&row[1]));
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn describe_reports_view_columns() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "active_types")
        .await
        .expect("describe over a view");
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "short_text", "status"]);
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn giant_cells_bounded_in_pages_and_capped_on_direct_reads() {
    let explorer = live_explorer().await;

    let mut request = browse(25);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    let page = explorer
        .fetch_page(FIXTURE_DB, "giant_cells", &request)
        .await
        .expect("page containing multi-megabyte cells must stay bounded");
    let payload_idx = page
        .columns
        .iter()
        .position(|column| column.name == "payload")
        .expect("payload column");
    for row in &page.rows {
        match &row[payload_idx] {
            TableCellValue::Text { value, truncated } => {
                assert!(
                    value.chars().count() <= 1024,
                    "preview must stay within MAX_PREVIEW_CHARACTERS"
                );
                assert!(*truncated || value == "tiny");
            }
            other => panic!("expected text preview, got {other:?}"),
        }
    }

    let under_cap = explorer
        .read_cell(
            FIXTURE_DB,
            "giant_cells",
            &CellReadRequest {
                target_column: "payload".to_owned(),
                primary_key_values: vec![pk("id", "2")],
            },
        )
        .await
        .expect("under-cap read");
    let under_cap = under_cap.expect("under-cap payload must survive whole");
    assert_eq!(under_cap.len(), 1_048_576);
    assert!(under_cap.chars().all(|c| c == 'a'));

    let over_cap = explorer
        .read_cell(
            FIXTURE_DB,
            "giant_cells",
            &CellReadRequest {
                target_column: "payload".to_owned(),
                primary_key_values: vec![pk("id", "3")],
            },
        )
        .await;
    match over_cap {
        Err(ConnectorError::BoundExceeded { kind, maximum }) => {
            assert_eq!(kind, "cell value");
            assert_eq!(maximum, 16 * 1024 * 1024);
        }
        other => panic!("over-cap read must be rejected with BoundExceeded, got {other:?}"),
    }
}

/// The regression this pins: a complete-table export used to reuse the browse
/// page, so every value over 1 KB was already truncated before it reached the
/// file.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn export_pages_carry_whole_values_while_browse_pages_stay_bounded() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "giant_cells")
        .await
        .expect("describe giant_cells");
    let payload_idx = columns
        .iter()
        .position(|column| column.name == "payload")
        .expect("payload column");

    let mut request = browse(25);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    let browsed = explorer
        .fetch_page(FIXTURE_DB, "giant_cells", &request)
        .await
        .expect("browse page");
    for row in &browsed.rows {
        if let TableCellValue::Text { value, truncated } = &row[payload_idx] {
            assert!(
                value.chars().count() <= 1024,
                "the browse page must stay a bounded preview"
            );
            assert!(*truncated || value == "tiny");
        }
    }

    // The export page asks for the same row and must return the whole value.
    let exported = explorer
        .fetch_export_page_with_columns(
            FIXTURE_DB,
            "giant_cells",
            &columns,
            &["id".to_owned()],
            &TableExportRequest {
                after_primary_key: None,
                offset: 0,
                // The 1 MiB row alone is larger than a preview page allows.
                page_size: 25,
            },
        )
        .await
        .expect("export page carrying whole values");
    let under_cap = &exported.rows[1][payload_idx];
    match under_cap {
        TableCellValue::Text { value, truncated } => {
            assert!(!truncated, "an export value is never a bounded preview");
            assert_eq!(value.chars().count(), 1_048_576);
            assert!(value.chars().all(|c| c == 'a'));
        }
        other => panic!("expected whole text, got {other:?}"),
    }
}

/// Keyset paging must visit every row exactly once, and the cursor it reports
/// must be the last row of the page it belongs to.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn export_keyset_paging_walks_every_row_exactly_once() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "export_heavy")
        .await
        .expect("describe export_heavy");
    let id_idx = columns
        .iter()
        .position(|column| column.name == "id")
        .expect("id column");

    let mut seen: Vec<u64> = Vec::new();
    let mut cursor: Option<Vec<PrimaryKeyValue>> = None;
    // Bounded so a paging bug fails the test instead of looping forever.
    for _ in 0..200 {
        let page = explorer
            .fetch_export_page_with_columns(
                FIXTURE_DB,
                "export_heavy",
                &columns,
                &["id".to_owned()],
                &TableExportRequest {
                    after_primary_key: cursor.clone(),
                    offset: 0,
                    page_size: 200,
                },
            )
            .await
            .expect("export page");
        for row in &page.rows {
            seen.push(expect_unsigned(&row[id_idx]));
        }
        if let Some(next) = page.next_primary_key {
            assert!(page.has_more, "a cursor implies more rows remain");
            cursor = Some(next);
        } else {
            assert!(!page.has_more, "no cursor means the table is exhausted");
            break;
        }
    }

    let expected = explorer
        .count_rows(FIXTURE_DB, "export_heavy", &columns, &browse(25))
        .await
        .expect("exact row count")
        .value;
    assert_eq!(
        seen.len() as u64,
        expected,
        "every row must be exported exactly once"
    );

    let mut sorted = seen.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        seen.len(),
        "keyset paging must never repeat a row"
    );
    assert!(sorted.windows(2).all(|pair| pair[0] < pair[1]));
}

/// A table with no primary key still exports, by counting rows.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn export_pages_a_keyless_table_by_row_count() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "no_pk")
        .await
        .expect("describe no_pk");

    let mut seen = 0;
    let mut offset = 0u64;
    for _ in 0..10 {
        let page = explorer
            .fetch_export_page_with_columns(
                FIXTURE_DB,
                "no_pk",
                &columns,
                &[],
                &TableExportRequest {
                    after_primary_key: None,
                    offset,
                    page_size: 25,
                },
            )
            .await
            .expect("keyless export page");
        assert!(
            page.next_primary_key.is_none(),
            "a table with no primary key reports no cursor"
        );
        seen += page.rows.len();
        offset += page.rows.len() as u64;
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seen, 3);
}

/// The read-only guarantee is enforced server-side as well as by the query
/// validator, so a statement that slips past validation still cannot commit.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_only_profile_session_cannot_write_even_if_the_validator_is_bypassed() {
    let readonly = MySqlExplorer::connect(&config_with(
        AccessMode::ReadOnly,
        TlsMode::Disabled,
        &password(),
    ))
    .await
    .expect("read-only profile connects");

    // A bypass of the same shape the validator refuses: the statement MySQL
    // sees is a write, but it is hidden inside a version comment.
    let bypassed = readonly
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT 1 /*!50000 INTO OUTFILE '/tmp/mydbms-should-not-exist' */".to_owned(),
                row_limit: 25,
            },
        )
        .await;
    assert_eq!(
        bypassed.err(),
        Some(ConnectorError::InvalidQuery),
        "a read-only profile must refuse an executable comment outright"
    );

    // A genuine write on the read-only session is rejected by MySQL itself
    // because the session was opened read-only, which is the defence-in-depth
    // the validator is not alone responsible for. Scoped to a row no other
    // test mutates, so the unchanged-data proof below stays valid even with
    // tests running in parallel (the same convention as
    // `read_only_mode_rejects_updates_without_data_change`).
    let write_attempt = readonly
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "UPDATE composite_pk SET note = 'bypass' WHERE tenant_id = 1 AND external_id = 'beta'"
                    .to_owned(),
                row_limit: 25,
            },
        )
        .await;
    assert!(write_attempt.is_err());

    // And the data is unchanged.
    let explorer = live_explorer().await;
    let note = explorer
        .read_cell(
            FIXTURE_DB,
            "composite_pk",
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: vec![pk("tenant_id", "1"), pk("external_id", "beta")],
            },
        )
        .await
        .expect("verification read");
    assert_eq!(
        note, None,
        "the rejected write must leave the NULL note alone"
    );
}

/// A read-write profile keeps the server default, so an executable comment is
/// still merely a validated read rather than an outright refusal.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_write_profile_still_runs_the_same_text_as_before() {
    let explorer = live_explorer().await;
    let page = explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT /* ordinary comment */ 1 AS one".to_owned(),
                row_limit: 25,
            },
        )
        .await
        .expect("read-write profile keeps the pre-existing behaviour");
    assert_eq!(page.rows.len(), 1);
}

/// `SELECT … INTO OUTFILE` is refused on a read-only profile; the row data
/// itself is untouched.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_only_profile_refuses_into_outfile() {
    let readonly = MySqlExplorer::connect(&config_with(
        AccessMode::ReadOnly,
        TlsMode::Disabled,
        &password(),
    ))
    .await
    .expect("read-only profile connects");
    let attempt = readonly
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT 1 AS one INTO OUTFILE '/tmp/mydbms-should-not-exist'".to_owned(),
                row_limit: 25,
            },
        )
        .await;
    assert_eq!(attempt.err(), Some(ConnectorError::InvalidQuery));
    assert!(
        !std::path::Path::new("/tmp/mydbms-should-not-exist").exists(),
        "a refused export must not leave a file behind"
    );
}

/// A `WITH`-led write is refused on a read-only profile, while the same shape
/// stays legal for a read-write profile.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_only_profile_refuses_writes_that_follow_a_with_clause() {
    let readonly = MySqlExplorer::connect(&config_with(
        AccessMode::ReadOnly,
        TlsMode::Disabled,
        &password(),
    ))
    .await
    .expect("read-only profile connects");
    assert_eq!(
        readonly
            .execute_query(
                FIXTURE_DB,
                &QueryRequest {
                    sql: "WITH c AS (SELECT 1) UPDATE composite_pk SET note = 'x'".to_owned(),
                    row_limit: 25,
                },
            )
            .await
            .err(),
        Some(ConnectorError::InvalidQuery)
    );

    let explorer = live_explorer().await;
    explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "WITH c AS (SELECT 1) SELECT * FROM c".to_owned(),
                row_limit: 25,
            },
        )
        .await
        .expect("an ordinary WITH read stays legal");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_prepare_once_matches_describe_columns_and_full_values() {
    let explorer = live_explorer().await;
    let described = explorer
        .describe_table(FIXTURE_DB, "types_kitchen")
        .await
        .expect("describe types_kitchen");
    let request = QueryRequest {
        sql: "SELECT id, short_text, long_text FROM types_kitchen ORDER BY id".to_owned(),
        row_limit: 25,
    };

    let page = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("ad-hoc query through the cached prepare");

    let query_names: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
    let described_names: Vec<&str> = described
        .iter()
        .filter(|column| matches!(column.name.as_str(), "id" | "short_text" | "long_text"))
        .map(|column| column.name.as_str())
        .collect();
    assert_eq!(query_names, described_names);
    let id_column = &page.columns[0];
    assert_eq!(
        id_column.data_type, "bigint unsigned",
        "prepared-statement type names must keep the unsigned marker"
    );
    // Result columns intentionally keep the hardcoded non-null mapping from
    // the previous describe-based path; pin it so a silent change surfaces.
    assert!(page.columns.iter().all(|column| !column.nullable));

    for cells in &page.rows {
        let id = match &cells[0] {
            TableCellValue::UnsignedInteger(value) => *value,
            other => panic!("id must decode as unsigned, got {other:?}"),
        };
        let full_long_text = explorer
            .read_cell(
                FIXTURE_DB,
                "types_kitchen",
                &CellReadRequest {
                    target_column: "long_text".to_owned(),
                    primary_key_values: vec![pk("id", &id.to_string())],
                },
            )
            .await
            .expect("full long_text read");
        match (&cells[2], full_long_text) {
            (TableCellValue::Text { value, truncated }, Some(full)) => {
                let full_head: String = full.chars().take(1_024).collect();
                if *truncated {
                    assert_eq!(*value, full_head);
                } else {
                    assert_eq!(*value, full);
                }
            }
            (TableCellValue::Null, None) => {}
            (cell, full) => {
                panic!("decoded cell {cell:?} must agree with focused read result {full:?}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn execute_query_bounds_each_row_during_streaming() {
    let explorer = live_explorer().await;
    let request = QueryRequest {
        sql: "SELECT id, long_text FROM types_kitchen".to_owned(),
        row_limit: MAX_QUERY_ROWS,
    };

    let page = explorer
        .execute_query(FIXTURE_DB, &request)
        .await
        .expect("streaming ad-hoc query");
    let mut saw_truncated = false;
    for cells in &page.rows {
        match &cells[1] {
            TableCellValue::Text { value, truncated } => {
                assert!(
                    value.chars().count() <= 1_024,
                    "every streamed cell must be converted to its bounded preview"
                );
                saw_truncated |= *truncated;
            }
            TableCellValue::Null => {}
            other => panic!("long_text must decode as text, got {other:?}"),
        }
    }
    assert!(
        saw_truncated,
        "the fixture's over-bound long_text row must surface as truncated"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn update_cell_with_supplied_columns_updates_then_restores() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(EXTRA_DB, "lonely")
        .await
        .expect("describe lonely");
    let identity = vec![pk("id", "2")];
    let primary_keys = explorer
        .describe_primary_key(EXTRA_DB, "lonely")
        .await
        .expect("describe lonely primary key");

    let rename = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity.clone(),
        new_value: Some("renamed-via-supplied-columns".to_owned()),
    };
    explorer
        .update_cell_with_columns(EXTRA_DB, "lonely", &columns, &primary_keys, &rename)
        .await
        .expect("supplied-columns update must apply");
    let renamed = explorer
        .read_cell_with_columns(
            EXTRA_DB,
            "lonely",
            &columns,
            &primary_keys,
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: identity.clone(),
            },
        )
        .await
        .expect("read after rename")
        .expect("renamed row must exist");
    assert_eq!(renamed, "renamed-via-supplied-columns");

    let restore = CellUpdateRequest {
        target_column: "note".to_owned(),
        primary_key_values: identity,
        new_value: None,
    };
    explorer
        .update_cell_with_columns(EXTRA_DB, "lonely", &columns, &primary_keys, &restore)
        .await
        .expect("supplied-columns restore must apply");
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn read_cell_with_supplied_columns_returns_full_long_text() {
    let explorer = live_explorer().await;
    let columns = explorer
        .describe_table(FIXTURE_DB, "types_kitchen")
        .await
        .expect("describe types_kitchen");
    let primary_keys = explorer
        .describe_primary_key(FIXTURE_DB, "types_kitchen")
        .await
        .expect("describe types_kitchen primary key");

    let value = explorer
        .read_cell_with_columns(
            FIXTURE_DB,
            "types_kitchen",
            &columns,
            &primary_keys,
            &CellReadRequest {
                target_column: "long_text".to_owned(),
                primary_key_values: vec![pk("id", "1")],
            },
        )
        .await
        .expect("supplied-columns cell read")
        .expect("row must exist");
    assert_eq!(value.chars().count(), 1_205);
    assert!(value.starts_with("HEAD-"));
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn delete_rows_rolls_back_when_any_row_is_missing() {
    let explorer = live_explorer().await;
    let existing = vec![pk("tenant_id", "2"), pk("external_id", "omega")];
    let request = RowDeleteRequest {
        rows: vec![
            existing.clone(),
            vec![pk("tenant_id", "99"), pk("external_id", "missing")],
        ],
    };
    assert_eq!(
        explorer
            .delete_rows(FIXTURE_DB, "composite_pk", &request)
            .await,
        Err(ConnectorError::RowCountMismatch {
            expected: 1,
            actual: 0
        })
    );
    let survivor = explorer
        .read_cell(
            FIXTURE_DB,
            "composite_pk",
            &CellReadRequest {
                target_column: "note".to_owned(),
                primary_key_values: existing,
            },
        )
        .await
        .expect("read after rollback");
    assert_eq!(survivor.as_deref(), Some("last"));
}

fn first_plan_cell(page: &TablePage) -> String {
    assert_eq!(page.rows.len(), 1, "EXPLAIN returns exactly one row");
    match &page.rows[0][0] {
        TableCellValue::Json { value, truncated } | TableCellValue::Text { value, truncated } => {
            assert!(
                !truncated,
                "the plan cell must not be truncated in this fixture"
            );
            value.clone()
        }
        other => panic!("unexpected EXPLAIN result cell: {other:?}"),
    }
}

/// Live proof for the F-121 plan lab and the SQL-console Explain actions:
/// plain EXPLAIN returns JSON, EXPLAIN ANALYZE returns TREE (`MySQL` 8 rejects
/// FORMAT=JSON with ANALYZE), and both parse into the same typed plan shape.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn explain_and_explain_analyze_return_parseable_live_plans() {
    fn has_actual_rows(node: &my_dbms_connectors::ExplainPlanNode) -> bool {
        node.actual_rows.is_some() || node.children.iter().any(has_actual_rows)
    }
    let explorer = live_explorer().await;
    let sql = format!("SELECT * FROM `{FIXTURE_DB}`.`types_kitchen` ORDER BY id LIMIT 5");

    let plain_page = run_query(&explorer, &format!("EXPLAIN FORMAT=JSON {sql}")).await;
    let plain_json = first_plan_cell(&plain_page);
    let plain_plan = my_dbms_connectors::parse_explain_plan(&plain_json, false)
        .expect("MySQL 8 EXPLAIN FORMAT=JSON must parse");
    assert!(
        plain_plan.root.is_some(),
        "plain plan must have a root node"
    );
    assert!(!plain_plan.analyze);

    let analyzed_page = run_query(&explorer, &format!("EXPLAIN ANALYZE {sql}")).await;
    let tree = first_plan_cell(&analyzed_page);
    assert!(
        tree.trim_start().starts_with("->"),
        "EXPLAIN ANALYZE must return TREE output, got: {tree}"
    );
    let analyze_plan = my_dbms_connectors::explain_tree::parse_explain_tree_plan(&tree, true);
    assert!(
        analyze_plan.root.is_some(),
        "ANALYZE plan must have a root node"
    );
    assert!(analyze_plan.analyze);
    assert!(
        analyze_plan.root.as_ref().is_some_and(has_actual_rows),
        "ANALYZE must report at least one measured row count: {tree}"
    );
}

/// F-108 data-quality profiling must run end-to-end against a live table,
/// including the keyless duplicate-key sample. The regression this pins: the
/// derived sample used to project only `dq_value` while the outer `GROUP BY`
/// referenced every key column, so `MySQL` rejected the statement with error
/// 1054 and the whole profile failed on every table.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn profile_column_data_quality_runs_on_keyed_and_keyless_tables() {
    let explorer = live_explorer().await;
    let cancelled = AtomicBool::new(false);

    // A table WITH a primary key: the duplicate-key metric stays in the result
    // but is reported unavailable and is never executed.
    let keyed_columns = explorer
        .describe_table(FIXTURE_DB, "types_kitchen")
        .await
        .expect("describe types_kitchen");
    let keyed_profile = explorer
        .profile_column_data_quality(
            DataQualityInput {
                database: FIXTURE_DB,
                table: "types_kitchen",
                column: "short_text",
                columns: &keyed_columns,
                filters: &[],
                has_primary_key: keyed_columns
                    .iter()
                    .any(|column| column.column_key.eq_ignore_ascii_case("PRI")),
            },
            &cancelled,
            None,
        )
        .await
        .expect("data-quality profile on a keyed table must succeed");
    assert_eq!(keyed_profile.database, FIXTURE_DB);
    assert_eq!(keyed_profile.table, "types_kitchen");
    assert_eq!(keyed_profile.column, "short_text");
    assert_eq!(keyed_profile.sampled_rows, 4, "four seeded kitchen rows");
    assert!(keyed_profile.exact, "four rows are below the sample cap");
    assert!(!keyed_profile.cancelled);
    assert_eq!(keyed_profile.metrics.len(), 6);
    let duplicate = keyed_profile
        .metrics
        .iter()
        .find(|metric| metric.kind == DataQualityMetricKind::DuplicateKey)
        .expect("duplicate-key metric line is always present");
    assert!(!duplicate.available);
    assert!(duplicate.value.is_empty());
    assert!(duplicate.sql.contains("GROUP BY"));

    // A keyless table: the duplicate-key check actually executes and returns
    // a sane bounded count (all three seeded rows are distinct).
    let keyless_columns = explorer
        .describe_table(FIXTURE_DB, "no_pk")
        .await
        .expect("describe no_pk");
    let keyless_profile = explorer
        .profile_column_data_quality(
            DataQualityInput {
                database: FIXTURE_DB,
                table: "no_pk",
                column: "label",
                columns: &keyless_columns,
                filters: &[],
                has_primary_key: false,
            },
            &cancelled,
            None,
        )
        .await
        .expect("data-quality profile on a keyless table must succeed");
    assert_eq!(keyless_profile.sampled_rows, 3, "three seeded keyless rows");
    assert!(keyless_profile.exact);
    let duplicate = keyless_profile
        .metrics
        .iter()
        .find(|metric| metric.kind == DataQualityMetricKind::DuplicateKey)
        .expect("duplicate-key metric on a keyless table");
    assert!(duplicate.available);
    assert_eq!(duplicate.value, "0", "all three keyless rows are distinct");
    assert!(duplicate.sql.contains("GROUP BY"));
    assert!(
        keyless_profile
            .metrics
            .iter()
            .all(|metric| metric.available),
        "every metric applies to a keyless table"
    );
}

// ---------------------------------------------------------------------------
// Live Contains-filter and query-path coverage on the seeded JSON fixture.
// `background_workflow` rows 3..8 are added only in the seed file; every test
// here is read-only except the deliberately failing statements.
// ---------------------------------------------------------------------------

fn background_request(filters: Vec<TableFilter>) -> TableBrowseRequest {
    let mut request = browse(100);
    request.sort = Some(table_sort("id", SortDirection::Ascending));
    request.filters = filters;
    request
}

async fn background_page(explorer: &MySqlExplorer, filters: Vec<TableFilter>) -> TablePage {
    explorer
        .fetch_page(
            FIXTURE_DB,
            "background_workflow",
            &background_request(filters),
        )
        .await
        .expect("Contains filter on background_workflow must run")
}

/// End-to-end guard for the ed6de504 fix: `Contains` binds its value literally
/// through `LOCATE(?, column)`, so a structured substring over a JSON column
/// matches only the rows whose *source* is the searched value. The seeded
/// tag-only row 6 proves there are no document-wide false positives.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn contains_filter_matches_substring_in_json_column() {
    let explorer = live_explorer().await;
    let pattern = "\"source\": \"newsletter\"";
    let page = background_page(
        &explorer,
        vec![filter(
            "utm_config",
            FilterOperator::Contains,
            Some(pattern),
        )],
    )
    .await;

    assert_eq!(
        page_ids(&page),
        [3, 4],
        "row 6 has 'newsletter' only in its tag and must not match"
    );
    assert!(!page.has_more);
    let doc_index = page
        .columns
        .iter()
        .position(|column| column.name == "utm_config")
        .expect("utm_config column");
    for (index, row) in page.rows.iter().enumerate() {
        let (doc, truncated) = expect_json(&row[doc_index]);
        assert!(doc.contains(pattern), "row {index} JSON: {doc}");
        assert!(
            !truncated,
            "a JSON fixture value is never preview-truncated"
        );
    }

    // Literal binding on the JSON column too: a quote-bearing payload neither
    // matches nor changes the table.
    let hostile = background_page(
        &explorer,
        vec![filter(
            "utm_config",
            FilterOperator::Contains,
            Some("\" OR 1=1 --"),
        )],
    )
    .await;
    assert!(hostile.rows.is_empty());
    let intact = background_page(&explorer, Vec::new()).await;
    assert_eq!(intact.rows.len(), 8, "hostile probe left all 8 rows intact");
}

/// `DoesNotContain` is the exact complement over non-NULL rows. Row 2's JSON is
/// SQL NULL, which satisfies neither predicate, so the two sets cover seven
/// of the eight seeded rows.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn not_contains_on_json_column_returns_complement() {
    let explorer = live_explorer().await;
    let pattern = "\"source\": \"newsletter\"";
    let included = page_ids(
        &background_page(
            &explorer,
            vec![filter(
                "utm_config",
                FilterOperator::Contains,
                Some(pattern),
            )],
        )
        .await,
    );
    let excluded = page_ids(
        &background_page(
            &explorer,
            vec![filter(
                "utm_config",
                FilterOperator::DoesNotContain,
                Some(pattern),
            )],
        )
        .await,
    );
    assert_eq!(included, [3, 4]);
    assert_eq!(excluded, [1, 5, 6, 7, 8]);

    let mut union = included;
    union.extend(excluded);
    union.sort_unstable();
    assert_eq!(
        union,
        (1..=8).filter(|id| *id != 2).collect::<Vec<_>>(),
        "every non-NULL JSON row belongs to exactly one side; the NULL row to neither"
    );
}

/// `%` and `_` are ordinary characters for `Contains` (it uses `LOCATE`, not
/// `LIKE`). Row 8 (`50XXaoff`) would match `LIKE '%50%_off%'` but must not match
/// the literal value `50%_off`.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn contains_filter_with_wildcard_chars_binds_literally() {
    let explorer = live_explorer().await;
    let page = background_page(
        &explorer,
        vec![filter(
            "utm_config",
            FilterOperator::Contains,
            Some("50%_off"),
        )],
    )
    .await;
    assert_eq!(
        page_ids(&page),
        [7],
        "the wildcard decoy row 8 must not match a literal substring"
    );
}

#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn contains_filter_on_utf8_and_emoji_text() {
    let explorer = live_explorer().await;

    let by_json = background_page(
        &explorer,
        vec![filter(
            "utm_config",
            FilterOperator::Contains,
            Some("日本語テキスト 🚀"),
        )],
    )
    .await;
    assert_eq!(page_ids(&by_json), [5]);
    let doc = cell_in(&by_json, 0, "utm_config");
    let (doc, truncated) = expect_json(doc);
    assert!(
        doc.contains("日本語テキスト 🚀 ✓"),
        "the whole multibyte value survives: {doc}"
    );
    assert!(!truncated);

    let by_name = background_page(
        &explorer,
        vec![filter(
            "name",
            FilterOperator::Contains,
            Some("🚀-campaign"),
        )],
    )
    .await;
    assert_eq!(page_ids(&by_name), [5]);
    let (name, truncated) = expect_text(cell_in(&by_name, 0, "name"));
    assert_eq!(name, "日本語-🚀-campaign");
    assert!(!truncated);
}

/// A one-second client query budget must cancel a ten-second `SLEEP` with the
/// stable timeout category, without leaving the pool unusable.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn query_timeout_cancels_sleep_and_reports_error() {
    let mut config = live_config();
    config.query_timeout_secs = Some(1);
    let explorer = MySqlExplorer::connect(&config)
        .await
        .expect("short-timeout explorer connects");

    let error = explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT SLEEP(10)".to_owned(),
                row_limit: 1,
            },
        )
        .await
        .expect_err("the one-second budget must fire before the ten-second sleep");
    assert_eq!(
        error,
        ConnectorError::OperationTimedOut {
            operation: "run query"
        }
    );

    let follow_up = explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT id FROM wide_rows WHERE id = 1".to_owned(),
                row_limit: 1,
            },
        )
        .await
        .expect("the pool must still hand out a usable connection after a timeout");
    assert_eq!(follow_up.rows.len(), 1);
    assert_eq!(expect_unsigned(&follow_up.rows[0][0]), 1);
}

/// One statement per request: a trailing second statement is refused by the
/// validator, while a semicolon inside a quoted literal is ordinary data.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn multi_statement_execute_is_rejected_live() {
    let explorer = live_explorer().await;
    for sql in [
        "SELECT 1; SELECT 2",
        "SELECT id FROM wide_rows; DROP TABLE wide_rows",
    ] {
        let error = explorer
            .execute_query(
                FIXTURE_DB,
                &QueryRequest {
                    sql: sql.to_owned(),
                    row_limit: 10,
                },
            )
            .await
            .expect_err("multi-statement text must never reach the server");
        assert_eq!(error, ConnectorError::InvalidQuery, "sql: {sql}");
    }

    let semicolon_in_string = explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT id FROM wide_rows WHERE name = 'row-;001' OR name = 'row-001'"
                    .to_owned(),
                row_limit: 10,
            },
        )
        .await
        .expect("a semicolon inside a string literal is allowed");
    assert_eq!(page_ids(&semicolon_in_string), [1]);

    let intact = explorer
        .fetch_page(FIXTURE_DB, "wide_rows", &browse(100))
        .await
        .expect("the rejected DROP must not have run");
    assert_eq!(intact.rows.len(), 60);
}

/// A server-rejected statement surfaces as a stable connector category and
/// does not poison the borrowed connection: the next query on the same
/// explorer succeeds.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn malformed_sql_returns_categorized_error_without_poisoning_pool() {
    let explorer = live_explorer().await;
    for sql in [
        "SELECT FROM wide_rows",
        "SELECT definitely_missing_column FROM wide_rows",
    ] {
        let error = explorer
            .execute_query(
                FIXTURE_DB,
                &QueryRequest {
                    sql: sql.to_owned(),
                    row_limit: 10,
                },
            )
            .await
            .expect_err("the server must reject this statement");
        assert_eq!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "run query"
            },
            "sql: {sql}"
        );
    }

    let good = explorer
        .execute_query(
            FIXTURE_DB,
            &QueryRequest {
                sql: "SELECT id FROM wide_rows WHERE id = 2".to_owned(),
                row_limit: 10,
            },
        )
        .await
        .expect("a rejected statement must not poison the pool");
    assert_eq!(page_ids(&good), [2]);
}

/// Export has no filter argument by design: it always walks the whole table.
/// What this pins is the cross-path contract: the exact `Contains` subset is
/// still identifiable in the whole-value export, each row appears exactly
/// once, and no exported value is a browse-style preview.
#[tokio::test]
#[ignore = "requires MYDBMS_TEST_MYSQL_URL"]
async fn export_with_contains_filter_preserves_contract() {
    let explorer = live_explorer().await;
    let pattern = "\"source\": \"newsletter\"";
    let filtered = background_page(
        &explorer,
        vec![filter(
            "utm_config",
            FilterOperator::Contains,
            Some(pattern),
        )],
    )
    .await;
    assert_eq!(page_ids(&filtered), [3, 4]);

    let columns = explorer
        .describe_table(FIXTURE_DB, "background_workflow")
        .await
        .expect("describe background_workflow");
    let count = explorer
        .count_rows(
            FIXTURE_DB,
            "background_workflow",
            &columns,
            &background_request(vec![filter(
                "utm_config",
                FilterOperator::Contains,
                Some(pattern),
            )]),
        )
        .await
        .expect("exact filter count");
    assert_eq!(count.value, 2);

    let doc_index = columns
        .iter()
        .position(|column| column.name == "utm_config")
        .expect("utm_config column");
    let export_page = explorer
        .fetch_export_page_with_columns(
            FIXTURE_DB,
            "background_workflow",
            &columns,
            &["id".to_owned()],
            &TableExportRequest {
                after_primary_key: None,
                offset: 0,
                page_size: 25,
            },
        )
        .await
        .expect("export page with whole values");
    assert!(!export_page.has_more);
    assert!(export_page.next_primary_key.is_none());

    let mut exported_ids = Vec::new();
    let mut exported_matching = Vec::new();
    for row in &export_page.rows {
        let id = expect_unsigned(&row[0]);
        exported_ids.push(id);
        // Row 2 has a SQL NULL JSON document: it is exported as Null, not as a
        // value, and satisfies neither Contains nor DoesNotContain.
        if row[doc_index] == TableCellValue::Null {
            continue;
        }
        let (doc, truncated) = expect_json(&row[doc_index]);
        assert!(!truncated, "an export value is never a bounded preview");
        if doc.contains(pattern) {
            exported_matching.push(id);
        }
        if id == 5 {
            assert!(
                doc.contains("日本語テキスト 🚀 ✓"),
                "multibyte JSON must survive export whole: {doc}"
            );
        }
    }
    exported_ids.sort_unstable();
    assert_eq!(
        exported_ids,
        (1..=8).collect::<Vec<_>>(),
        "every row is exported exactly once"
    );
    assert_eq!(
        exported_matching,
        page_ids(&filtered),
        "the export's full-value rows agree exactly with the Contains subset"
    );
}
