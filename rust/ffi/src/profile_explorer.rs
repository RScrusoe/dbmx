//! Engine dispatch for a connection profile. The FFI holds one of these per
//! profile so the rest of the engine can keep calling the shared
//! [`DatabaseExplorer`] surface regardless of which database is behind it.

use my_dbms_connectors::{
    cross_tenant_compare::{RowComparison, StructureComparison},
    d1::D1Explorer,
    schema_diagnostics::SchemaScan,
    CatalogPage, ColumnDescription, ConnectorError, DatabaseExplorer, DatabaseName,
    KeysetBrowsePage, MySqlExplorer, TableExportPage, TableName, TableOverview, TablePage,
    TableRowCount,
};
use my_dbms_domain::{
    CellReadRequest, CellUpdateRequest, QueryRequest, RowDeleteRequest, TableBrowseRequest,
    TableExportRequest,
};
use std::sync::atomic::AtomicBool;

#[derive(Clone)]
pub(crate) enum ProfileExplorer {
    MySql(MySqlExplorer),
    D1(D1Explorer),
}

impl ProfileExplorer {
    pub(crate) async fn describe_primary_key(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<String>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.describe_primary_key(database, table).await,
            Self::D1(explorer) => explorer.describe_primary_key(database, table).await,
        }
    }

    pub(crate) async fn table_overview(
        &self,
        database: &str,
        table: &str,
    ) -> Result<TableOverview, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.table_overview(database, table).await,
            Self::D1(explorer) => explorer.table_overview(database, table).await,
        }
    }

    /// Rust-only: explicit metadata-only schema scan. D1 has no
    /// `information_schema` catalog, so it reports an unsupported operation
    /// rather than guessing at `SQLite` metadata.
    pub(crate) async fn scan_schema(&self, database: &str) -> Result<SchemaScan, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.scan_schema(database).await,
            Self::D1(_) => Err(ConnectorError::UnsupportedOperation {
                operation: "schema diagnostics scan",
            }),
        }
    }

    /// Rust-only explicit structure comparison of two databases on this one
    /// profile. D1 has no cross-database metadata catalog and reports it as
    /// unsupported rather than guessing.
    pub(crate) async fn compare_structure(
        &self,
        left_database: &str,
        right_database: &str,
    ) -> Result<StructureComparison, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .compare_structure(left_database, right_database)
                    .await
            }
            Self::D1(_) => Err(ConnectorError::UnsupportedOperation {
                operation: "cross-database structure comparison",
            }),
        }
    }

    /// Rust-only explicit row comparison of one table in two databases on this
    /// one profile. Cancellation is checked between bounded pages.
    pub(crate) async fn compare_table_rows(
        &self,
        left_database: &str,
        right_database: &str,
        table: &str,
        page_size: u32,
        cancelled: &AtomicBool,
    ) -> Result<RowComparison, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .compare_table_rows(left_database, right_database, table, page_size, cancelled)
                    .await
            }
            Self::D1(_) => Err(ConnectorError::UnsupportedOperation {
                operation: "cross-database row comparison",
            }),
        }
    }

    /// Rust-only: executes one ad-hoc query and writes its server connection id
    /// into `capture_slot` as soon as the pooled connection is acquired. Each
    /// caller owns a private slot, so a concurrent query cannot overwrite it.
    /// D1 has no `KILL QUERY` analogue and leaves the slot empty.
    pub(crate) async fn execute_query_with_connection_id(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
        capture_slot: Option<&std::sync::Arc<std::sync::Mutex<Option<u64>>>>,
    ) -> Result<TablePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .execute_query_with_connection_id(database, request, row_cap, capture_slot)
                    .await
            }
            Self::D1(_) => {
                self.execute_query_buffered(database, request, row_cap)
                    .await
            }
        }
    }

    /// Rust-only: the server connection id captured from the most recent
    /// ad-hoc query. `None` for D1, which has no `MySQL` `KILL QUERY` analogue.
    #[must_use]
    pub(crate) fn last_mysql_query_connection_id(&self) -> Option<u64> {
        match self {
            Self::MySql(explorer) => explorer.last_query_connection_id(),
            Self::D1(_) => None,
        }
    }

    /// Rust-only keyset browse entry point. `MySQL` uses a primary-key range;
    /// D1 keeps its existing OFFSET page and reports no continuation cursor.
    pub(crate) async fn fetch_keyset_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
        cursor: Option<&[my_dbms_domain::PrimaryKeyValue]>,
    ) -> Result<KeysetBrowsePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .fetch_keyset_page_with_columns(database, table, columns, request, cursor)
                    .await
            }
            Self::D1(explorer) => explorer
                .fetch_page_with_columns(database, table, columns, request)
                .await
                .map(|page| KeysetBrowsePage {
                    page,
                    next_primary_key: None,
                }),
        }
    }

    /// Rust-only continuation path: one execution buffers up to `row_cap`
    /// rows. Both engines reuse the same statement policy as `execute_query`.
    pub(crate) async fn execute_query_buffered(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
    ) -> Result<TablePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .execute_query_buffered(database, request, row_cap)
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .execute_query_buffered(database, request, row_cap)
                    .await
            }
        }
    }
}

impl DatabaseExplorer for ProfileExplorer {
    async fn test_connection(&self) -> Result<(), ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.test_connection().await,
            Self::D1(explorer) => explorer.test_connection().await,
        }
    }

    async fn list_databases(
        &self,
        search: Option<&str>,
        limit: u32,
    ) -> Result<CatalogPage<DatabaseName>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.list_databases(search, limit).await,
            Self::D1(explorer) => explorer.list_databases(search, limit).await,
        }
    }

    async fn resolve_database(
        &self,
        database: &str,
    ) -> Result<Option<DatabaseName>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.resolve_database(database).await,
            Self::D1(explorer) => explorer.resolve_database(database).await,
        }
    }

    async fn list_tables(&self, database: &str) -> Result<CatalogPage<TableName>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.list_tables(database).await,
            Self::D1(explorer) => explorer.list_tables(database).await,
        }
    }

    async fn describe_table(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<ColumnDescription>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.describe_table(database, table).await,
            Self::D1(explorer) => explorer.describe_table(database, table).await,
        }
    }

    async fn fetch_page(
        &self,
        database: &str,
        table: &str,
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.fetch_page(database, table, request).await,
            Self::D1(explorer) => explorer.fetch_page(database, table, request).await,
        }
    }

    async fn fetch_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .fetch_page_with_columns(database, table, columns, request)
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .fetch_page_with_columns(database, table, columns, request)
                    .await
            }
        }
    }

    async fn fetch_export_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &TableExportRequest,
    ) -> Result<TableExportPage, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .fetch_export_page_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .fetch_export_page_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
        }
    }

    async fn estimate_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .estimate_rows(database, table, columns, request)
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .estimate_rows(database, table, columns, request)
                    .await
            }
        }
    }

    async fn count_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.count_rows(database, table, columns, request).await,
            Self::D1(explorer) => explorer.count_rows(database, table, columns, request).await,
        }
    }

    async fn update_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.update_cell(database, table, request).await,
            Self::D1(explorer) => explorer.update_cell(database, table, request).await,
        }
    }

    async fn update_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .update_cell_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .update_cell_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
        }
    }

    async fn read_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.read_cell(database, table, request).await,
            Self::D1(explorer) => explorer.read_cell(database, table, request).await,
        }
    }

    async fn read_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .read_cell_with_columns(database, table, columns, primary_key_columns, request)
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .read_cell_with_columns(database, table, columns, primary_key_columns, request)
                    .await
            }
        }
    }

    async fn delete_rows(
        &self,
        database: &str,
        table: &str,
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.delete_rows(database, table, request).await,
            Self::D1(explorer) => explorer.delete_rows(database, table, request).await,
        }
    }

    async fn delete_rows_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        match self {
            Self::MySql(explorer) => {
                explorer
                    .delete_rows_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
            Self::D1(explorer) => {
                explorer
                    .delete_rows_with_columns(
                        database,
                        table,
                        columns,
                        primary_key_columns,
                        request,
                    )
                    .await
            }
        }
    }

    async fn create_table_sql(
        &self,
        database: &str,
        table: &str,
    ) -> Result<String, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.create_table_sql(database, table).await,
            Self::D1(explorer) => explorer.create_table_sql(database, table).await,
        }
    }

    async fn execute_query(
        &self,
        database: &str,
        request: &QueryRequest,
    ) -> Result<TablePage, ConnectorError> {
        match self {
            Self::MySql(explorer) => explorer.execute_query(database, request).await,
            Self::D1(explorer) => explorer.execute_query(database, request).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_connectors::cross_tenant_compare::StructureDifferenceKind;
    use my_dbms_connectors::TableCellValue;
    use my_dbms_domain::{AccessMode, ConnectionConfig, PrimaryKeyValue, TlsMode};
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime")
    }

    fn d1_explorer(wrangler: impl Into<PathBuf>) -> ProfileExplorer {
        ProfileExplorer::D1(D1Explorer::new(wrangler, "shop1", None))
    }

    fn write_fake_wrangler(path: &Path, stdout_json: &str) {
        use std::os::unix::fs::PermissionsExt;

        fs::write(path, format!("#!/bin/sh\nprintf '%s' '{stdout_json}'\n"))
            .expect("write fake wrangler");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make fake wrangler executable");
    }

    fn column(name: &str, data_type: &str) -> ColumnDescription {
        ColumnDescription {
            name: name.to_owned(),
            data_type: data_type.to_owned(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        }
    }

    #[test]
    fn d1_metadata_operations_report_exact_unsupported_operation_names() {
        let explorer = d1_explorer("/nonexistent/wrangler-for-tests");
        let runtime = runtime();

        let scan = runtime.block_on(explorer.scan_schema("shop1"));
        assert_eq!(
            scan.expect_err("D1 has no schema catalog"),
            ConnectorError::UnsupportedOperation {
                operation: "schema diagnostics scan"
            }
        );

        let structure = runtime.block_on(explorer.compare_structure("shop1", "shop1_other"));
        assert_eq!(
            structure.expect_err("D1 has no cross-database metadata catalog"),
            ConnectorError::UnsupportedOperation {
                operation: "cross-database structure comparison"
            }
        );

        let rows = runtime.block_on(explorer.compare_table_rows(
            "shop1",
            "shop1_other",
            "events",
            25,
            &AtomicBool::new(false),
        ));
        assert_eq!(
            rows.expect_err("D1 has no cross-database row comparison"),
            ConnectorError::UnsupportedOperation {
                operation: "cross-database row comparison"
            }
        );
    }

    #[test]
    fn d1_keyset_browse_returns_an_offset_page_without_a_cursor() {
        let directory = tempfile::tempdir().expect("test directory");
        let wrangler = directory.path().join("wrangler");
        write_fake_wrangler(
            &wrangler,
            r#"[{"results":[{"id":7,"name":"alpha"}],"success":true,"meta":{}}]"#,
        );
        let explorer = d1_explorer(&wrangler);
        let columns = [column("id", "INTEGER"), column("name", "TEXT")];
        let request = TableBrowseRequest {
            offset: 7,
            page_size: 25,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        };
        let cursor = [PrimaryKeyValue {
            column: "id".to_owned(),
            value: "5".to_owned(),
        }];

        let page = runtime()
            .block_on(explorer.fetch_keyset_page_with_columns(
                "shop1",
                "shops",
                &columns,
                &request,
                Some(&cursor),
            ))
            .expect("fake wrangler returns one OFFSET page");

        assert_eq!(page.next_primary_key, None);
        assert_eq!(page.page.offset, 7);
        assert_eq!(page.page.page_size, 25);
        assert!(!page.page.has_more);
        assert_eq!(page.page.columns.len(), 2);
        assert_eq!(page.page.rows.len(), 1);
        assert_eq!(page.page.rows[0][0], TableCellValue::SignedInteger(7));
        assert_eq!(
            page.page.rows[0][1],
            TableCellValue::Text {
                value: "alpha".to_owned(),
                truncated: false,
            }
        );
    }

    #[test]
    fn d1_ad_hoc_query_never_captures_a_mysql_connection_id() {
        let directory = tempfile::tempdir().expect("test directory");
        let wrangler = directory.path().join("wrangler");
        write_fake_wrangler(
            &wrangler,
            r#"[{"results":[{"id":1,"name":"first"}],"success":true,"meta":{}}]"#,
        );
        let explorer = d1_explorer(&wrangler);
        let request = QueryRequest {
            sql: "SELECT id, name FROM shops".to_owned(),
            row_limit: 25,
        };
        let runtime = runtime();

        let empty_slot = Arc::new(Mutex::new(None));
        let page = runtime
            .block_on(explorer.execute_query_with_connection_id(
                "shop1",
                &request,
                25,
                Some(&empty_slot),
            ))
            .expect("fake wrangler returns one query page");
        assert_eq!(
            page.columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        assert_eq!(page.rows.len(), 1);
        assert_eq!(*empty_slot.lock().expect("capture slot lock"), None);
        assert_eq!(explorer.last_mysql_query_connection_id(), None);

        let preserved_slot = Arc::new(Mutex::new(Some(42_u64)));
        runtime
            .block_on(explorer.execute_query_with_connection_id(
                "shop1",
                &request,
                25,
                Some(&preserved_slot),
            ))
            .expect("second ad-hoc query succeeds");
        assert_eq!(
            *preserved_slot.lock().expect("capture slot lock"),
            Some(42),
            "D1 must never write a server connection id into the caller's slot"
        );
        assert_eq!(explorer.last_mysql_query_connection_id(), None);
    }

    /// One fake wrangler whose answer depends on the statement it is given, so
    /// every D1 dispatch arm can be driven from a single in-memory explorer.
    const DISPATCH_WRANGLER: &str = r#"#!/bin/sh
SQL=
PREV=
for ARG in "$@"; do
  case "$PREV" in --command) SQL="$ARG" ;; esac
  PREV="$ARG"
done
case "$SQL" in
  *pragma_table_info*) printf '%s' '[{"results":[{"name":"id","type":"INTEGER","not_null":1,"pk":1},{"name":"name","type":"TEXT","not_null":0,"pk":0}],"success":true,"meta":{}}]' ;;
  *pragma_index*) printf '%s' '[{"results":[],"success":true,"meta":{}}]' ;;
  *COUNT*) printf '%s' '[{"results":[{"row_count":3}],"success":true,"meta":{}}]' ;;
  *sqlite_master*) printf '%s' '[{"results":[{"name":"shops","sql":"CREATE TABLE shops (id INTEGER)"}],"success":true,"meta":{}}]' ;;
  *UPDATE*|*DELETE*) printf '%s' '[{"results":[],"success":true,"meta":{"changes":1,"duration":0}}]' ;;
  *'AS cell'*) printf '%s' '[{"results":[{"cell":"alpha"}],"success":true,"meta":{}}]' ;;
  *) printf '%s' '[{"results":[{"id":7,"name":"alpha"}],"success":true,"meta":{}}]' ;;
esac
"#;

    fn write_dispatch_wrangler(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        fs::write(path, DISPATCH_WRANGLER).expect("write dispatch wrangler");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("make dispatch wrangler executable");
    }

    fn d1_explorer_with_mode(wrangler: &Path, access_mode: AccessMode) -> ProfileExplorer {
        ProfileExplorer::D1(D1Explorer::new(wrangler, "shop1", None).with_access_mode(access_mode))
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

    fn pk(column: &str, value: &str) -> PrimaryKeyValue {
        PrimaryKeyValue {
            column: column.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn d1_trait_methods_dispatch_read_paths_to_the_fake_wrangler() {
        let directory = tempfile::tempdir().expect("test directory");
        let wrangler = directory.path().join("wrangler");
        write_dispatch_wrangler(&wrangler);
        let explorer = d1_explorer_with_mode(&wrangler, AccessMode::ReadOnly);
        let runtime = runtime();
        let db = "shop1";

        runtime
            .block_on(explorer.test_connection())
            .expect("test connection");

        let databases = runtime
            .block_on(explorer.list_databases(Some("shop"), 10))
            .expect("list databases");
        assert_eq!(databases.items, [DatabaseName("shop1".to_owned())]);
        assert!(!databases.has_more);
        assert_eq!(
            runtime
                .block_on(explorer.resolve_database(db))
                .expect("resolve known database"),
            Some(DatabaseName("shop1".to_owned()))
        );
        assert_eq!(
            runtime
                .block_on(explorer.resolve_database("other"))
                .expect("resolve unknown database"),
            None
        );

        let tables = runtime
            .block_on(explorer.list_tables(db))
            .expect("list tables");
        assert_eq!(tables.items, [TableName("shops".to_owned())]);

        let columns = runtime
            .block_on(explorer.describe_table(db, "shops"))
            .expect("describe table");
        assert_eq!(
            columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );

        let request = browse(25);
        let page = runtime
            .block_on(explorer.fetch_page(db, "shops", &request))
            .expect("fetch page");
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0][0], TableCellValue::SignedInteger(7));
        assert_eq!(page.offset, 0);
        assert_eq!(page.page_size, 25);

        let with_columns = runtime
            .block_on(explorer.fetch_page_with_columns(db, "shops", &columns, &request))
            .expect("fetch page with columns");
        assert_eq!(with_columns.rows, page.rows);

        let count = runtime
            .block_on(explorer.count_rows(db, "shops", &columns, &request))
            .expect("count rows");
        assert_eq!(
            count,
            TableRowCount {
                value: 3,
                is_exact: true
            }
        );
        let estimate = runtime
            .block_on(explorer.estimate_rows(db, "shops", &columns, &request))
            .expect("estimate rows");
        assert_eq!(estimate, count);

        let read_request = CellReadRequest {
            target_column: "name".to_owned(),
            primary_key_values: vec![pk("id", "7")],
        };
        assert_eq!(
            runtime
                .block_on(explorer.read_cell(db, "shops", &read_request))
                .expect("read cell")
                .as_deref(),
            Some("alpha")
        );
        assert_eq!(
            runtime
                .block_on(explorer.read_cell_with_columns(
                    db,
                    "shops",
                    &columns,
                    &["id".to_owned()],
                    &read_request,
                ))
                .expect("read cell with columns")
                .as_deref(),
            Some("alpha")
        );

        let sql = runtime
            .block_on(explorer.create_table_sql(db, "shops"))
            .expect("create table sql");
        assert_eq!(sql, "CREATE TABLE shops (id INTEGER)");

        let query = QueryRequest {
            sql: "SELECT id, name FROM shops".to_owned(),
            row_limit: 25,
        };
        let query_page = runtime
            .block_on(explorer.execute_query(db, &query))
            .expect("execute query");
        assert_eq!(query_page.rows.len(), 1);
        assert_eq!(
            query_page
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        let buffered = runtime
            .block_on(explorer.execute_query_buffered(db, &query, 25))
            .expect("buffered query");
        assert_eq!(buffered.rows, query_page.rows);

        let export = runtime
            .block_on(explorer.fetch_export_page_with_columns(
                db,
                "shops",
                &columns,
                &["id".to_owned()],
                &TableExportRequest {
                    after_primary_key: None,
                    offset: 0,
                    page_size: 25,
                },
            ))
            .expect_err("D1 export is unsupported");
        assert_eq!(
            export,
            ConnectorError::UnsupportedOperation {
                operation: "d1 export"
            }
        );

        assert_eq!(
            runtime
                .block_on(explorer.describe_primary_key(db, "shops"))
                .expect("describe primary key"),
            ["id".to_owned()]
        );
        let overview = runtime
            .block_on(explorer.table_overview(db, "shops"))
            .expect("table overview");
        assert_eq!(
            overview
                .columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "name"]
        );
        assert_eq!(overview.stats.engine.as_deref(), Some("SQLite"));
    }

    #[test]
    fn d1_trait_methods_dispatch_write_paths_to_the_fake_wrangler() {
        let directory = tempfile::tempdir().expect("test directory");
        let wrangler = directory.path().join("wrangler");
        write_dispatch_wrangler(&wrangler);
        let explorer = d1_explorer_with_mode(&wrangler, AccessMode::ReadWrite);
        let runtime = runtime();
        let db = "shop1";
        let columns = vec![column("id", "INTEGER"), column("name", "TEXT")];
        let update = CellUpdateRequest {
            target_column: "name".to_owned(),
            primary_key_values: vec![pk("id", "7")],
            new_value: Some("alpha".to_owned()),
        };

        runtime
            .block_on(explorer.update_cell(db, "shops", &update))
            .expect("update cell");
        runtime
            .block_on(explorer.update_cell_with_columns(
                db,
                "shops",
                &columns,
                &["id".to_owned()],
                &update,
            ))
            .expect("update cell with columns");

        let delete = RowDeleteRequest {
            rows: vec![vec![pk("id", "7")]],
        };
        assert_eq!(
            runtime
                .block_on(explorer.delete_rows(db, "shops", &delete))
                .expect("delete rows"),
            1
        );
        assert_eq!(
            runtime
                .block_on(explorer.delete_rows_with_columns(
                    db,
                    "shops",
                    &columns,
                    &["id".to_owned()],
                    &delete,
                ))
                .expect("delete rows with columns"),
            1
        );
    }

    fn live_mysql_explorer(
        runtime: &tokio::runtime::Runtime,
        access_mode: AccessMode,
    ) -> ProfileExplorer {
        let env_or = |name: &str, fallback: &str| {
            std::env::var(name).unwrap_or_else(|_| fallback.to_owned())
        };
        let port = env_or("MYSQL_TEST_PORT", "13306")
            .parse()
            .expect("test port parses");
        let config = ConnectionConfig {
            host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
            port,
            username: env_or("MYSQL_TEST_USERNAME", "root"),
            password: env_or("MYSQL_TEST_PASSWORD", "mydbms-test"),
            access_mode,
            tls_mode: TlsMode::Disabled,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        };
        ProfileExplorer::MySql(
            runtime
                .block_on(MySqlExplorer::connect(&config))
                .expect("live MySQL connects"),
        )
    }

    fn live_database() -> String {
        std::env::var("MYSQL_TEST_DATABASE").unwrap_or_else(|_| "mydbms_it".to_owned())
    }

    #[test]
    #[ignore = "requires the live MYSQL_TEST_* fixture database"]
    fn mysql_inherent_methods_dispatch_to_the_live_connector() {
        let runtime = runtime();
        let explorer = live_mysql_explorer(&runtime, AccessMode::ReadWrite);
        let db = live_database();

        assert_eq!(
            runtime
                .block_on(explorer.describe_primary_key(&db, "created_ts"))
                .expect("describe primary key"),
            ["id".to_owned()]
        );

        let overview = runtime
            .block_on(explorer.table_overview(&db, "created_ts"))
            .expect("table overview");
        assert!(overview.columns.iter().any(|column| column.name == "id"));
        assert_eq!(overview.stats.engine.as_deref(), Some("InnoDB"));

        let scan = runtime
            .block_on(explorer.scan_schema(&db))
            .expect("schema scan");
        assert!(scan.tables_examined >= 10);
        assert!(scan.rows_examined >= scan.tables_examined);
        assert!(scan.findings.iter().any(|finding| {
            finding.check_id == "no-primary-key" && finding.object_name == "no_pk"
        }));

        let structure = runtime
            .block_on(explorer.compare_structure(&db, "mydbms_it_extra"))
            .expect("structure compare");
        assert!(structure.tables_left > structure.tables_right);
        assert_eq!(structure.tables_common, 0);
        assert!(structure.differences.iter().any(|finding| {
            finding.kind == StructureDifferenceKind::TableOnlyInLeft
                && finding.table == "created_ts"
        }));
        assert!(structure.differences.iter().any(|finding| {
            finding.kind == StructureDifferenceKind::TableOnlyInRight && finding.table == "lonely"
        }));

        let rows = runtime
            .block_on(explorer.compare_table_rows(
                &db,
                &db,
                "created_ts",
                25,
                &AtomicBool::new(false),
            ))
            .expect("row compare");
        assert_eq!((rows.left_rows, rows.right_rows), (3, 3));
        assert_eq!((rows.added, rows.missing, rows.changed), (0, 0, 0));
        assert!(!rows.key_fallback_used);
        assert!(!rows.counts_only);

        let keyless = runtime
            .block_on(explorer.compare_table_rows(&db, &db, "no_pk", 25, &AtomicBool::new(false)))
            .expect("keyless row compare");
        assert!(keyless.counts_only);
        assert!(keyless.key_fallback_used);
        assert_eq!((keyless.left_rows, keyless.right_rows), (3, 3));

        let cancelled = runtime
            .block_on(explorer.compare_table_rows(
                &db,
                &db,
                "created_ts",
                25,
                &AtomicBool::new(true),
            ))
            .expect("cancelled row compare");
        assert!(cancelled.cancelled);
        assert_eq!((cancelled.left_rows, cancelled.right_rows), (0, 0));

        let slot = Arc::new(Mutex::new(None));
        let query = QueryRequest {
            sql: "SELECT id, label FROM created_ts".to_owned(),
            row_limit: 25,
        };
        let query_page = runtime
            .block_on(explorer.execute_query_with_connection_id(&db, &query, 25, Some(&slot)))
            .expect("ad-hoc query");
        assert_eq!(query_page.rows.len(), 3);
        let captured = *slot.lock().expect("capture slot lock");
        assert!(captured.is_some_and(|id| id > 0));
        assert_eq!(explorer.last_mysql_query_connection_id(), captured);

        let buffered = runtime
            .block_on(explorer.execute_query_buffered(&db, &query, 25))
            .expect("buffered ad-hoc query");
        assert_eq!(buffered.rows, query_page.rows);

        let columns = runtime
            .block_on(explorer.describe_table(&db, "wide_rows"))
            .expect("describe wide_rows");
        let keyset = runtime
            .block_on(explorer.fetch_keyset_page_with_columns(
                &db,
                "wide_rows",
                &columns,
                &browse(25),
                None,
            ))
            .expect("keyset page");
        assert_eq!(keyset.page.rows.len(), 25);
        assert!(keyset.page.has_more);
        assert!(keyset.next_primary_key.is_some());
    }

    #[test]
    #[ignore = "requires the live MYSQL_TEST_* fixture database"]
    #[allow(clippy::too_many_lines)]
    fn mysql_trait_methods_dispatch_to_the_live_connector() {
        let runtime = runtime();
        let explorer = live_mysql_explorer(&runtime, AccessMode::ReadWrite);
        let db = live_database();

        runtime
            .block_on(explorer.test_connection())
            .expect("test connection");

        let databases = runtime
            .block_on(explorer.list_databases(Some(&db), 100))
            .expect("list databases");
        assert!(databases.items.contains(&DatabaseName(db.clone())));
        assert!(!databases.has_more);
        assert_eq!(
            runtime
                .block_on(explorer.resolve_database(&db))
                .expect("resolve known database"),
            Some(DatabaseName(db.clone()))
        );
        assert_eq!(
            runtime
                .block_on(explorer.resolve_database("definitely_no_such_database"))
                .expect("resolve unknown database"),
            None
        );

        let tables = runtime
            .block_on(explorer.list_tables(&db))
            .expect("list tables");
        assert!(tables.items.contains(&TableName("created_ts".to_owned())));

        let columns = runtime
            .block_on(explorer.describe_table(&db, "created_ts"))
            .expect("describe table");
        assert_eq!(
            columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "label", "timecreated", "updated_at"]
        );

        let request = browse(25);
        let page = runtime
            .block_on(explorer.fetch_page(&db, "created_ts", &request))
            .expect("fetch page");
        assert_eq!(page.rows.len(), 3);
        let with_columns = runtime
            .block_on(explorer.fetch_page_with_columns(&db, "created_ts", &columns, &request))
            .expect("fetch page with columns");
        assert_eq!(with_columns.rows, page.rows);

        let export = runtime
            .block_on(explorer.fetch_export_page_with_columns(
                &db,
                "created_ts",
                &columns,
                &["id".to_owned()],
                &TableExportRequest {
                    after_primary_key: None,
                    offset: 0,
                    page_size: 25,
                },
            ))
            .expect("export page");
        assert_eq!(export.rows.len(), 3);
        assert!(!export.has_more);
        assert_eq!(export.next_primary_key, None);

        assert_eq!(
            runtime
                .block_on(explorer.count_rows(&db, "created_ts", &columns, &request))
                .expect("count rows"),
            TableRowCount {
                value: 3,
                is_exact: true
            }
        );
        let estimate = runtime
            .block_on(explorer.estimate_rows(&db, "created_ts", &columns, &request))
            .expect("estimate rows");
        assert_eq!(estimate.value, 0);
        assert!(!estimate.is_exact);

        let create_sql = runtime
            .block_on(explorer.create_table_sql(&db, "created_ts"))
            .expect("create table sql");
        assert!(create_sql.contains("CREATE TABLE"));
        assert!(create_sql.contains("created_ts"));

        let read_request = CellReadRequest {
            target_column: "label".to_owned(),
            primary_key_values: vec![pk("id", "2")],
        };
        assert_eq!(
            runtime
                .block_on(explorer.read_cell(&db, "created_ts", &read_request))
                .expect("read cell")
                .as_deref(),
            Some("middle")
        );
        assert_eq!(
            runtime
                .block_on(explorer.read_cell_with_columns(
                    &db,
                    "created_ts",
                    &columns,
                    &["id".to_owned()],
                    &read_request,
                ))
                .expect("read cell with columns")
                .as_deref(),
            Some("middle")
        );

        let bad_db = "";
        let update = CellUpdateRequest {
            target_column: "label".to_owned(),
            primary_key_values: vec![pk("id", "2")],
            new_value: Some("middle".to_owned()),
        };
        let invalid = ConnectorError::InvalidIdentifier { kind: "database" };
        assert_eq!(
            runtime
                .block_on(explorer.update_cell(bad_db, "created_ts", &update))
                .expect_err("update guarded"),
            invalid
        );
        assert_eq!(
            runtime
                .block_on(explorer.update_cell_with_columns(
                    bad_db,
                    "created_ts",
                    &columns,
                    &["id".to_owned()],
                    &update,
                ))
                .expect_err("update with columns guarded"),
            invalid
        );
        let delete = RowDeleteRequest {
            rows: vec![vec![pk("id", "2")]],
        };
        assert_eq!(
            runtime
                .block_on(explorer.delete_rows(bad_db, "created_ts", &delete))
                .expect_err("delete guarded"),
            invalid
        );
        assert_eq!(
            runtime
                .block_on(explorer.delete_rows_with_columns(
                    bad_db,
                    "created_ts",
                    &columns,
                    &["id".to_owned()],
                    &delete,
                ))
                .expect_err("delete with columns guarded"),
            invalid
        );

        let query = QueryRequest {
            sql: "SELECT id, label FROM created_ts".to_owned(),
            row_limit: 25,
        };
        let query_page = runtime
            .block_on(explorer.execute_query(&db, &query))
            .expect("execute query");
        assert_eq!(query_page.rows.len(), 3);
    }
}
