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
