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
    use my_dbms_connectors::TableCellValue;
    use my_dbms_domain::PrimaryKeyValue;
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
}
