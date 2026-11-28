//! Cloudflare D1 access through the `wrangler` CLI.
//!
//! Every statement runs as `wrangler d1 execute <database> --remote --json --command`,
//! so authentication stays with the user's existing `wrangler login` and the app
//! never stores an API token. wrangler cannot bind parameters on this path, so
//! user values are inlined as escaped SQL literals.
//!
//! Writes are only allowed on read-write profiles and are still gated before
//! wrangler starts. Writes run in one `--command` batch, which D1 executes as a
//! SQL transaction: a failing statement rolls back the whole batch, and every
//! statement result carries `meta.changes` so row-count contracts hold exactly
//! like the `MySQL` path (`UPDATE` must touch exactly 1 row; every per-row
//! `DELETE` must delete exactly 1 row).

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use my_dbms_domain::{
    AccessMode, CellReadRequest, CellUpdateRequest, FilterOperator, PrimaryKeyValue, QueryRequest,
    RowDeleteRequest, SortDirection, TableBrowseRequest, TableExportRequest, TableFilter,
    TableSort,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::process::Command;

use crate::{
    parse_in_list, query_may_write, validate_bound, CatalogPage, ColumnDescription, ConnectorError,
    DatabaseExplorer, DatabaseName, TableCellValue, TableExportPage, TableIndexDescription,
    TableLoadMetrics, TableName, TableOverview, TablePage, TableRowCount, TableStats,
    MAX_CELL_UPDATE_VALUE_BYTES, MAX_CREATE_TABLE_SQL_BYTES, MAX_PAGE_ROWS,
    MAX_QUERY_CONTINUATION_ROWS, MAX_QUERY_ROWS,
};

/// Upper bound for one wrangler round trip, which includes the Cloudflare request.
const D1_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest SQL text sent to wrangler, keeping the command line well under OS argv limits.
const D1_SQL_BYTES_MAX: u32 = 64 * 1024;
/// D1 accepts longer names than `MySQL` does, so this is a sanity bound, not a limit.
const D1_IDENTIFIER_BYTES_MAX: usize = 128;
/// Text cells longer than this are previewed and flagged, matching the grid's bounded previews.
const D1_TEXT_PREVIEW_CHARS: usize = 1024;
/// Most tables one catalog call returns. wrangler returns whole result sets, so the
/// catalog is capped here and the extra row only sets `has_more`.
const D1_CATALOG_TABLES_MAX: usize = 500;

// `_cf_*` tables are Cloudflare internals: listing them is fine, but describing or
// reading them fails with SQLITE_AUTH, so they stay out of the explorer.
const LIST_TABLES_SQL: &str = "SELECT name FROM sqlite_master \
    WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' AND substr(name, 1, 4) <> '_cf_' \
    ORDER BY name";

const DATABASE_KIND: &str = "database";
const TABLE_KIND: &str = "table";

pub type D1Row = Map<String, Value>;

/// One column from `pragma_table_info`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct D1Column {
    name: String,
    declared_type: String,
    not_null: bool,
    /// 1-based position inside the primary key, or 0 when the column is not part of it.
    primary_key_position: u32,
}

impl D1Column {
    fn to_description(&self) -> ColumnDescription {
        ColumnDescription {
            name: self.name.clone(),
            data_type: self.declared_type.clone(),
            nullable: !self.not_null,
            column_key: if self.primary_key_position > 0 {
                "PRI".to_owned()
            } else {
                String::new()
            },
            is_auto_increment: false,
        }
    }
}

/// Wrangler-backed handle to one D1 database, reached through the `wrangler` CLI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct D1Explorer {
    wrangler: PathBuf,
    database: String,
    account_id: Option<String>,
    /// Profile access mode. Read-only profiles reject every write before
    /// wrangler starts, mirroring the pooled `MySQL` explorer.
    access_mode: AccessMode,
    /// Replaces the child `PATH`. wrangler is a Node script, so `node` must resolve.
    search_path: Option<OsString>,
    /// Child working directory. wrangler writes a `.wrangler` cache into it, and a
    /// Finder-launched app starts in `/`, where that write fails.
    working_dir: Option<PathBuf>,
}

impl D1Explorer {
    /// `wrangler` is the program to run, for example the path from [`locate_wrangler`].
    /// `database` is a D1 database name or UUID. The account id is not a secret and
    /// is only passed through to wrangler.
    #[must_use]
    pub fn new(
        wrangler: impl Into<PathBuf>,
        database: impl Into<String>,
        account_id: Option<String>,
    ) -> Self {
        Self {
            wrangler: wrangler.into(),
            database: database.into(),
            account_id,
            access_mode: AccessMode::ReadOnly,
            search_path: None,
            working_dir: None,
        }
    }

    /// Sets the profile access mode used by the write guards.
    #[must_use]
    pub fn with_access_mode(mut self, access_mode: AccessMode) -> Self {
        self.access_mode = access_mode;
        self
    }

    /// Sets the child `PATH`, for example the value from [`d1_search_path`].
    #[must_use]
    pub fn with_search_path(mut self, search_path: OsString) -> Self {
        self.search_path = Some(search_path);
        self
    }

    /// Sets the child working directory, for example the value from [`d1_working_dir`].
    /// The directory must already exist.
    #[must_use]
    pub fn with_working_dir(mut self, working_dir: PathBuf) -> Self {
        self.working_dir = Some(working_dir);
        self
    }

    /// Returns the primary-key column names in key order, or an empty list when the
    /// table has no primary key.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorError::InvalidIdentifier`] for an unusable table name, or a
    /// wrangler failure.
    pub async fn describe_primary_key(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<String>, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        Ok(primary_key_names(&self.describe_columns(table).await?))
    }

    /// Returns columns plus indexes for one table. D1 has no table-level statistics
    /// comparable to `MySQL`, so the statistics block is left empty.
    ///
    /// # Errors
    ///
    /// Returns [`ConnectorError::TableHasNoColumns`] for an unknown table, or a
    /// wrangler failure.
    pub async fn table_overview(
        &self,
        database: &str,
        table: &str,
    ) -> Result<TableOverview, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        let columns = self.describe_columns(table).await?;
        if columns.is_empty() {
            return Err(ConnectorError::TableHasNoColumns);
        }
        let indexes = self.describe_indexes(table).await?;
        Ok(TableOverview {
            columns: columns.iter().map(D1Column::to_description).collect(),
            indexes,
            stats: TableStats {
                engine: Some("SQLite".to_owned()),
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
            },
        })
    }

    fn validate_database(&self, database: &str) -> Result<(), ConnectorError> {
        if database == self.database {
            Ok(())
        } else {
            Err(ConnectorError::InvalidIdentifier {
                kind: DATABASE_KIND,
            })
        }
    }

    async fn describe_columns(&self, table: &str) -> Result<Vec<D1Column>, ConnectorError> {
        validate_table_name(table)?;
        self.run_read_only(&describe_table_sql(table))
            .await?
            .iter()
            .map(column_from_row)
            .collect()
    }

    async fn describe_indexes(
        &self,
        table: &str,
    ) -> Result<Vec<TableIndexDescription>, ConnectorError> {
        let rows = self.run_read_only(&index_columns_sql(table)).await?;
        group_index_rows(&rows)
    }

    /// Runs one wrangler `d1 execute` invocation and returns raw stdout. Writes
    /// pass `--yes` so any interactive remote confirmation prompt auto-answers
    /// against the non-interactive (null-stdin) child process.
    async fn spawn_execute(
        &self,
        sql: &str,
        auto_confirm: bool,
    ) -> Result<Vec<u8>, ConnectorError> {
        let mut command = Command::new(&self.wrangler);
        command
            .args([
                "d1",
                "execute",
                self.database.as_str(),
                "--remote",
                "--json",
                "--command",
                sql,
            ])
            .stdin(Stdio::null())
            // Dropping the future after a timeout must also stop the wrangler process.
            .kill_on_drop(true);
        if auto_confirm {
            command.arg("--yes");
        }
        if let Some(account_id) = &self.account_id {
            command.env("CLOUDFLARE_ACCOUNT_ID", account_id);
        }
        if let Some(search_path) = &self.search_path {
            command.env("PATH", search_path);
        }
        if let Some(working_dir) = &self.working_dir {
            command.current_dir(working_dir);
        }

        let output = tokio::time::timeout(D1_COMMAND_TIMEOUT, command.output())
            .await
            .map_err(|_| ConnectorError::OperationTimedOut {
                operation: "d1 execute",
            })?
            .map_err(|_| ConnectorError::ConnectionFailed {
                operation: "d1 spawn",
            })?;
        // Stderr is dropped on purpose: wrangler errors can echo account details.
        if !output.status.success() {
            return Err(ConnectorError::DatabaseOperation {
                operation: "d1 execute",
            });
        }
        Ok(output.stdout)
    }

    /// Executes one read statement and returns its result rows.
    async fn execute_statement(&self, sql: &str) -> Result<Vec<D1Row>, ConnectorError> {
        let stdout = self.spawn_execute(sql, false).await?;
        parse_execute_output(&String::from_utf8_lossy(&stdout))
    }

    /// Executes a batch of statements this module built itself, one wrangler
    /// round trip. D1 runs the batch as one SQL transaction, so a failing
    /// statement rolls back every prior statement in the call.
    async fn execute_write_batch(&self, sql: &str) -> Result<Vec<StatementOutput>, ConnectorError> {
        let stdout = self.spawn_execute(sql, true).await?;
        parse_statement_outputs(&String::from_utf8_lossy(&stdout))
    }

    /// Guards shared by both write entry points. Read-only profiles and
    /// unusable identifiers are rejected before wrangler can run.
    fn guard_write(&self, database: &str, table: &str) -> Result<(), ConnectorError> {
        if self.access_mode == AccessMode::ReadOnly {
            return Err(ConnectorError::ReadOnly);
        }
        self.validate_database(database)?;
        validate_table_name(table)
    }

    /// Runs SQL this module built itself. The shape check still runs so a
    /// builder bug cannot send a write.
    async fn run_read_only(&self, sql: &str) -> Result<Vec<D1Row>, ConnectorError> {
        validate_statement_shape(sql)?;
        self.execute_statement(sql).await
    }

    /// Decode up to `row_cap` rows in one execution. The display `row_limit`
    /// is still bounded and the read-only statement gate still applies; only
    /// the buffered row count differs from `execute_query`.
    ///
    /// # Errors
    ///
    /// Returns a stable connector error for an unknown database, an invalid
    /// row limit, a statement rejected by the read-only gate, or a failed
    /// query execution.
    pub async fn execute_query_buffered(
        &self,
        database: &str,
        request: &QueryRequest,
        row_cap: u32,
    ) -> Result<TablePage, ConnectorError> {
        self.validate_database(database)?;
        validate_bound("query rows", request.row_limit, MAX_QUERY_ROWS)?;
        validate_read_only_query(&request.sql)?;
        let mut rows = self.execute_statement(&request.sql).await?;
        let bounded_cap = row_cap.min(MAX_QUERY_CONTINUATION_ROWS);
        let row_cap = bounded_cap as usize;
        let has_more = rows.len() > row_cap;
        rows.truncate(row_cap);
        let columns = rows.first().map_or_else(Vec::new, columns_from_row);
        Ok(TablePage {
            rows: rows.iter().map(|row| row_cells(row, &columns)).collect(),
            columns,
            offset: 0,
            page_size: bounded_cap,
            has_more,
            metrics: TableLoadMetrics::default(),
            effective_sort: None,
        })
    }
}

impl DatabaseExplorer for D1Explorer {
    async fn test_connection(&self) -> Result<(), ConnectorError> {
        self.run_read_only("SELECT 1").await.map(|_| ())
    }

    async fn list_databases(
        &self,
        search: Option<&str>,
        limit: u32,
    ) -> Result<CatalogPage<DatabaseName>, ConnectorError> {
        let matches_search = search.map_or(true, |fragment| {
            self.database
                .to_lowercase()
                .contains(&fragment.to_lowercase())
        });
        let mut items = Vec::new();
        if matches_search && limit > 0 {
            items.push(DatabaseName(self.database.clone()));
        }
        Ok(CatalogPage {
            items,
            has_more: false,
        })
    }

    async fn resolve_database(
        &self,
        database: &str,
    ) -> Result<Option<DatabaseName>, ConnectorError> {
        Ok((database == self.database).then(|| DatabaseName(self.database.clone())))
    }

    async fn list_tables(&self, database: &str) -> Result<CatalogPage<TableName>, ConnectorError> {
        self.validate_database(database)?;
        let mut tables = self
            .run_read_only(&list_tables_sql())
            .await?
            .iter()
            .map(|row| text_field(row, "name").map(TableName))
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = tables.len() > D1_CATALOG_TABLES_MAX;
        tables.truncate(D1_CATALOG_TABLES_MAX);
        Ok(CatalogPage {
            items: tables,
            has_more,
        })
    }

    async fn describe_table(
        &self,
        database: &str,
        table: &str,
    ) -> Result<Vec<ColumnDescription>, ConnectorError> {
        self.validate_database(database)?;
        Ok(self
            .describe_columns(table)
            .await?
            .iter()
            .map(D1Column::to_description)
            .collect())
    }

    async fn fetch_page(
        &self,
        database: &str,
        table: &str,
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        let columns = self.describe_table(database, table).await?;
        self.fetch_page_with_columns(database, table, &columns, request)
            .await
    }

    async fn fetch_page_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TablePage, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        validate_bound("page rows", request.page_size, MAX_PAGE_ROWS)?;
        require_columns(columns)?;
        let effective_sort = resolve_sort(request, columns)?;
        let statement = browse_page_sql(table, columns, request, effective_sort.as_ref())?;
        let mut rows = self.run_read_only(&statement).await?;
        // One extra row tells the grid whether another page exists.
        let page_size = request.page_size as usize;
        let has_more = rows.len() > page_size;
        rows.truncate(page_size);
        Ok(TablePage {
            columns: columns.to_vec(),
            rows: rows.iter().map(|row| row_cells(row, columns)).collect(),
            offset: request.offset,
            page_size: request.page_size,
            has_more,
            metrics: TableLoadMetrics::default(),
            effective_sort,
        })
    }

    async fn fetch_export_page_with_columns(
        &self,
        _database: &str,
        _table: &str,
        _columns: &[ColumnDescription],
        _primary_key_columns: &[String],
        _request: &TableExportRequest,
    ) -> Result<TableExportPage, ConnectorError> {
        Err(unsupported_d1_operation("d1 export"))
    }

    async fn estimate_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        self.count_rows(database, table, columns, request).await
    }

    /// D1 has no optimizer estimate that differs from a count, so this always
    /// returns the exact value.
    async fn count_rows(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        request: &TableBrowseRequest,
    ) -> Result<TableRowCount, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        require_columns(columns)?;
        let filter_clause = where_clause(columns, &request.filters)?;
        let statement = format!(
            "SELECT COUNT(*) AS row_count FROM {}{filter_clause}",
            quote_identifier(table)
        );
        let rows = self.run_read_only(&statement).await?;
        let value = rows
            .first()
            .and_then(|row| row.get("row_count"))
            .and_then(Value::as_u64)
            .ok_or_else(parse_error)?;
        Ok(TableRowCount {
            value,
            is_exact: true,
        })
    }

    async fn update_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        self.guard_write(database, table)?;
        let columns = self.describe_columns(table).await?;
        let primary_key = primary_key_names(&columns);
        let descriptions: Vec<ColumnDescription> =
            columns.iter().map(D1Column::to_description).collect();
        self.update_cell_with_columns(database, table, &descriptions, &primary_key, request)
            .await
    }

    async fn update_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellUpdateRequest,
    ) -> Result<(), ConnectorError> {
        self.guard_write(database, table)?;
        let statement = build_cell_update_statement(table, columns, primary_key_columns, request)?;
        let mut outputs = self.execute_write_batch(&statement).await?;
        if outputs.len() != 1 {
            return Err(parse_error());
        }
        let output = outputs.swap_remove(0);
        require_statement_change(output, "d1 cell update")
    }

    async fn read_cell(
        &self,
        database: &str,
        table: &str,
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        self.validate_database(database)?;
        let columns = self.describe_columns(table).await?;
        let descriptions: Vec<ColumnDescription> =
            columns.iter().map(D1Column::to_description).collect();
        let primary_key = primary_key_names(&columns);
        self.read_cell_with_columns(database, table, &descriptions, &primary_key, request)
            .await
    }

    async fn read_cell_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &CellReadRequest,
    ) -> Result<Option<String>, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        require_column(columns, &request.target_column)?;
        let predicate = primary_key_predicate(primary_key_columns, &request.primary_key_values)?;
        let statement = format!(
            "SELECT {} AS cell FROM {} WHERE {predicate} LIMIT 1",
            quote_identifier(&request.target_column),
            quote_identifier(table)
        );
        let rows = self.run_read_only(&statement).await?;
        let row = rows.first().ok_or(ConnectorError::DatabaseOperation {
            operation: "d1 read cell",
        })?;
        cell_text(row.get("cell").unwrap_or(&Value::Null))
    }

    async fn delete_rows(
        &self,
        database: &str,
        table: &str,
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        self.guard_write(database, table)?;
        let columns = self.describe_columns(table).await?;
        let primary_key = primary_key_names(&columns);
        let descriptions: Vec<ColumnDescription> =
            columns.iter().map(D1Column::to_description).collect();
        self.delete_rows_with_columns(database, table, &descriptions, &primary_key, request)
            .await
    }

    async fn delete_rows_with_columns(
        &self,
        database: &str,
        table: &str,
        columns: &[ColumnDescription],
        primary_key_columns: &[String],
        request: &RowDeleteRequest,
    ) -> Result<u64, ConnectorError> {
        self.guard_write(database, table)?;
        let statements = build_row_delete_statements(table, columns, primary_key_columns, request)?;
        let batch = statements.join("; ");
        validate_write_sql(&batch)?;
        let outputs = self.execute_write_batch(&batch).await?;
        if outputs.len() != statements.len() {
            return Err(parse_error());
        }
        for output in outputs {
            require_statement_change(output, "d1 row delete")?;
        }
        Ok(statements.len() as u64)
    }

    async fn create_table_sql(
        &self,
        database: &str,
        table: &str,
    ) -> Result<String, ConnectorError> {
        self.validate_database(database)?;
        validate_table_name(table)?;
        let statement = format!(
            "SELECT sql FROM sqlite_master WHERE type IN ('table', 'view') AND name = {}",
            sql_string_literal(table)?
        );
        let rows = self.run_read_only(&statement).await?;
        let definition = rows
            .first()
            .map(|row| text_field(row, "sql"))
            .transpose()?
            .ok_or(ConnectorError::DatabaseOperation {
                operation: "d1 create table",
            })?;
        if definition.len() > MAX_CREATE_TABLE_SQL_BYTES as usize {
            return Err(ConnectorError::BoundExceeded {
                kind: "create table sql",
                maximum: MAX_CREATE_TABLE_SQL_BYTES,
            });
        }
        Ok(definition)
    }

    async fn execute_query(
        &self,
        database: &str,
        request: &QueryRequest,
    ) -> Result<TablePage, ConnectorError> {
        self.validate_database(database)?;
        validate_bound("query rows", request.row_limit, MAX_QUERY_ROWS)?;
        validate_read_only_query(&request.sql)?;
        let mut rows = self.execute_statement(&request.sql).await?;
        let row_limit = request.row_limit as usize;
        let has_more = rows.len() > row_limit;
        rows.truncate(row_limit);
        let columns = rows.first().map_or_else(Vec::new, columns_from_row);
        Ok(TablePage {
            rows: rows.iter().map(|row| row_cells(row, &columns)).collect(),
            columns,
            offset: 0,
            page_size: request.row_limit,
            has_more,
            metrics: TableLoadMetrics::default(),
            effective_sort: None,
        })
    }
}

/// Picks the wrangler program: an explicit path wins, then the usual install
/// locations, then bare `wrangler` on `PATH`. A Finder-launched app does not
/// inherit the shell `PATH`, which is why the install locations are checked.
#[must_use]
pub fn locate_wrangler(home: &Path, configured: Option<&Path>) -> PathBuf {
    if let Some(path) = configured {
        return path.to_path_buf();
    }
    wrangler_candidates(home)
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from("wrangler"))
}

fn wrangler_candidates(home: &Path) -> [PathBuf; 3] {
    [
        home.join(".bun/bin/wrangler"),
        PathBuf::from("/opt/homebrew/bin/wrangler"),
        PathBuf::from("/usr/local/bin/wrangler"),
    ]
}

/// `PATH` for the wrangler child. Its shim starts with `#!/usr/bin/env node`, and a
/// Finder-launched app inherits no shell `PATH`, so the node directories of the
/// common version managers are added explicitly.
#[must_use]
pub fn d1_search_path(home: &Path) -> OsString {
    let mut dirs: Vec<PathBuf> = nvm_node_bin_dir(home)
        .into_iter()
        .chain(node_shim_bin_dirs(home))
        .collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    std::env::join_paths(dirs).unwrap_or_else(|_| OsString::from("/usr/bin:/bin"))
}

/// Home-relative node shim directories other than nvm's. A bun-installed
/// wrangler is itself a `#!/usr/bin/env node` shim, and Volta is the usual
/// provider of the `node` such shebangs resolve, so both directories must be
/// reachable from the child `PATH`.
fn node_shim_bin_dirs(home: &Path) -> impl Iterator<Item = PathBuf> {
    [home.join(".volta/bin"), home.join(".bun/bin")]
        .into_iter()
        .filter(|dir| dir.is_dir())
}

/// Working directory for the wrangler child. It lives in the app's own cache folder so
/// wrangler's cache never lands in the launch directory or the user's project folders.
#[must_use]
pub fn d1_working_dir(home: &Path) -> PathBuf {
    home.join("Library/Caches/MyDBMS/wrangler")
}

/// Picks the nvm default node when it is installed, otherwise the highest installed version.
fn nvm_node_bin_dir(home: &Path) -> Option<PathBuf> {
    let versions_dir = home.join(".nvm/versions/node");
    let installed: Vec<(String, Vec<u64>, PathBuf)> = fs::read_dir(versions_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let version = version_numbers(&name)?;
            let bin = entry.path().join("bin");
            bin.join("node").is_file().then_some((name, version, bin))
        })
        .collect();

    let default_alias = fs::read_to_string(home.join(".nvm/alias/default")).ok();
    let default_name = default_alias.as_deref().map(str::trim);
    installed
        .iter()
        .find(|(name, _, _)| Some(name.as_str()) == default_name)
        .or_else(|| installed.iter().max_by(|a, b| a.1.cmp(&b.1)))
        .map(|(_, _, bin)| bin.clone())
}

/// `v22.23.1` → `[22, 23, 1]`. Non-version directory names return `None`.
fn version_numbers(name: &str) -> Option<Vec<u64>> {
    name.strip_prefix('v')?
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

#[derive(Deserialize)]
struct StatementOutput {
    success: bool,
    #[serde(default, deserialize_with = "null_to_empty_results")]
    results: Vec<D1Row>,
    #[serde(default)]
    meta: Option<StatementMeta>,
}

/// Write statements return no rows, and remote D1 renders that as `"results":
/// null` while mo does as `[]`; both mean an empty result set.
fn null_to_empty_results<'de, D>(deserializer: D) -> Result<Vec<D1Row>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<D1Row>>::deserialize(deserializer)?.unwrap_or_default())
}

/// `meta` from one statement result. `changes` is documented on every remote
/// D1 write result, but local miniflare output omits it, so it stays optional.
#[derive(Deserialize)]
struct StatementMeta {
    #[serde(default)]
    changes: Option<u64>,
}

/// Reads the `--json` array that wrangler prints, one entry per statement,
/// validating every entry the operation requires.
fn parse_statement_outputs(stdout: &str) -> Result<Vec<StatementOutput>, ConnectorError> {
    serde_json::from_str(stdout).map_err(|_| parse_error())
}

/// Reads the `--json` array that wrangler prints, one entry per statement.
/// Reads run exactly one statement, which is why `parse_execute_output` keeps
/// the first entry.
fn parse_execute_output(stdout: &str) -> Result<Vec<D1Row>, ConnectorError> {
    let mut statements = parse_statement_outputs(stdout)?;
    if statements.is_empty() {
        return Err(parse_error());
    }
    let statement = statements.remove(0);
    if !statement.success {
        return Err(ConnectorError::DatabaseOperation {
            operation: "d1 execute",
        });
    }
    Ok(statement.results)
}

/// Holds every write statement to its exact row-count contract: the
/// confirmation dialog showed the user one row targeted. A missing `changes`
/// value is treated as an unusable result rather than a silent success.
fn require_statement_change(
    statement: StatementOutput,
    operation: &'static str,
) -> Result<(), ConnectorError> {
    if !statement.success {
        return Err(ConnectorError::DatabaseOperation { operation });
    }
    match statement.meta.and_then(|meta| meta.changes) {
        Some(1) => Ok(()),
        Some(actual) => Err(ConnectorError::RowCountMismatch {
            expected: 1,
            actual,
        }),
        None => Err(parse_error()),
    }
}

fn parse_error() -> ConnectorError {
    ConnectorError::DatabaseOperation {
        operation: "d1 parse",
    }
}

fn unsupported_d1_operation(operation: &'static str) -> ConnectorError {
    ConnectorError::UnsupportedOperation { operation }
}

fn text_field(row: &D1Row, key: &str) -> Result<String, ConnectorError> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(parse_error())
}

fn integer_field(row: &D1Row, key: &str) -> Result<i64, ConnectorError> {
    row.get(key).and_then(Value::as_i64).ok_or(parse_error())
}

fn column_from_row(row: &D1Row) -> Result<D1Column, ConnectorError> {
    Ok(D1Column {
        name: text_field(row, "name")?,
        declared_type: text_field(row, "type")?,
        not_null: integer_field(row, "not_null")? != 0,
        primary_key_position: u32::try_from(integer_field(row, "pk")?)
            .map_err(|_| parse_error())?,
    })
}

fn columns_from_row(row: &D1Row) -> Vec<ColumnDescription> {
    row.keys()
        .map(|name| ColumnDescription {
            name: name.clone(),
            data_type: String::new(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        })
        .collect()
}

fn primary_key_names(columns: &[D1Column]) -> Vec<String> {
    let mut keyed: Vec<&D1Column> = columns
        .iter()
        .filter(|column| column.primary_key_position > 0)
        .collect();
    keyed.sort_by_key(|column| column.primary_key_position);
    keyed
        .into_iter()
        .map(|column| column.name.clone())
        .collect()
}

fn list_tables_sql() -> String {
    format!("{LIST_TABLES_SQL} LIMIT {}", D1_CATALOG_TABLES_MAX + 1)
}

fn describe_table_sql(table: &str) -> String {
    format!(
        "SELECT name, type, \"notnull\" AS not_null, pk FROM pragma_table_info({}) ORDER BY cid",
        sql_string_literal_unchecked(table)
    )
}

/// One row per (index, column) pair. Expression index parts have no column name
/// and come back as NULL, which [`group_index_rows`] skips.
fn index_columns_sql(table: &str) -> String {
    format!(
        "SELECT il.name AS index_name, il.\"unique\" AS is_unique, il.origin AS origin, \
         ii.name AS column_name \
         FROM pragma_index_list({}) AS il \
         JOIN pragma_index_info(il.name) AS ii \
         ORDER BY il.name, ii.seqno",
        sql_string_literal_unchecked(table)
    )
}

fn group_index_rows(rows: &[D1Row]) -> Result<Vec<TableIndexDescription>, ConnectorError> {
    let mut indexes: Vec<TableIndexDescription> = Vec::new();
    for row in rows {
        let Some(column) = row.get("column_name").and_then(Value::as_str) else {
            continue;
        };
        let name = text_field(row, "index_name")?;
        if !indexes.last().is_some_and(|index| index.name == name) {
            indexes.push(TableIndexDescription {
                name,
                columns: Vec::new(),
                is_unique: integer_field(row, "is_unique")? != 0,
                is_primary: text_field(row, "origin")? == "pk",
                index_type: "BTREE".to_owned(),
                cardinality: None,
            });
        }
        if let Some(index) = indexes.last_mut() {
            index.columns.push(column.to_owned());
        }
    }
    Ok(indexes)
}

fn require_columns(columns: &[ColumnDescription]) -> Result<(), ConnectorError> {
    if columns.is_empty() {
        Err(ConnectorError::TableHasNoColumns)
    } else {
        Ok(())
    }
}

fn require_column(columns: &[ColumnDescription], name: &str) -> Result<(), ConnectorError> {
    if columns.iter().any(|column| column.name == name) {
        Ok(())
    } else {
        Err(ConnectorError::InvalidBrowseRequest)
    }
}

/// One bounded write statement: no NUL bytes and small enough for the wrangler
/// command line. Total-delete batches share this bound in [`delete_rows_with_columns`].
fn validate_write_sql(sql: &str) -> Result<(), ConnectorError> {
    if sql.len() > D1_SQL_BYTES_MAX as usize || sql.contains('\0') {
        return Err(ConnectorError::BoundExceeded {
            kind: "write statement",
            maximum: D1_SQL_BYTES_MAX,
        });
    }
    Ok(())
}

/// D1 builds its own write statements instead of reusing the `MySQL` builders:
/// those quote with backticks, bind `?` placeholders (wrangler cannot bind),
/// and enforce the 64-byte `MySQL` identifier allowance, while `SQLite` table and
/// column names reach the D1 bound. Identities are validated through
/// [`primary_key_predicate`], which the read path already trusts.
///
/// Builds the exact `UPDATE` wrangler executes, with `SQLite` literals already
/// inlined. `None` deliberately renders `NULL`, like the pooled `MySQL` path.
fn build_cell_update_statement(
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellUpdateRequest,
) -> Result<String, ConnectorError> {
    validate_table_name(table)?;
    require_column(columns, &request.target_column)
        .map_err(|error| map_d1_identity_error(error, ConnectorError::InvalidCellUpdate))?;
    let predicate = primary_key_predicate(primary_key_columns, &request.primary_key_values)
        .map_err(|error| map_d1_identity_error(error, ConnectorError::InvalidCellUpdate))?;
    let value = match request.new_value.as_deref() {
        None => "NULL".to_owned(),
        Some(value) => sql_string_literal(value)
            .map_err(|error| map_d1_identity_error(error, ConnectorError::InvalidCellUpdate))?,
    };
    let statement = format!(
        "UPDATE {} SET {} = {value} WHERE {predicate}",
        quote_identifier(table),
        quote_identifier(&request.target_column)
    );
    validate_write_sql(&statement)?;
    Ok(statement)
}

/// One `DELETE` per row so each statement can be held to exactly one deleted
/// row; the batch executes as one D1 transaction with MySQL-semantics rollback.
fn build_row_delete_statements(
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &RowDeleteRequest,
) -> Result<Vec<String>, ConnectorError> {
    validate_table_name(table)?;
    require_columns(columns)?;
    validate_d1_row_delete_request(request)?;
    request
        .rows
        .iter()
        .map(|row| {
            let predicate = primary_key_predicate(primary_key_columns, row)
                .map_err(|error| map_d1_identity_error(error, ConnectorError::InvalidRowDelete))?;
            let statement = format!("DELETE FROM {} WHERE {predicate}", quote_identifier(table));
            validate_write_sql(&statement)?;
            Ok(statement)
        })
        .collect()
}

/// D1-local delete request validation: bounded count and per-row completeness
/// are surfaced as [`ConnectorError::InvalidRowDelete`] like the `MySQL` path,
/// while per-row identity details are validated with the same fallback in
/// [`build_row_delete_statements`].
fn validate_d1_row_delete_request(request: &RowDeleteRequest) -> Result<(), ConnectorError> {
    if request.rows.is_empty() || request.rows.len() > crate::MAX_ROW_DELETE_COUNT {
        return Err(ConnectorError::InvalidRowDelete);
    }
    Ok(())
}

/// Identity problems detected by [`primary_key_predicate`] use `InvalidBrowseRequest`
/// because it also serves the read paths; writes must report their own stable
/// error kind, so a browse-shaped error is re-labeled with the write caller's.
fn map_d1_identity_error(error: ConnectorError, fallback: ConnectorError) -> ConnectorError {
    match error {
        ConnectorError::InvalidBrowseRequest => fallback,
        other => other,
    }
}

/// Renders the exact `UPDATE` wrangler would execute, for the confirmation
/// dialog. Built by the same [`build_cell_update_statement`] the executor uses,
/// so the preview cannot drift from the run.
///
/// # Errors
///
/// Returns the same validation errors the executor would for this request.
pub fn preview_cell_update_sql(
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &CellUpdateRequest,
) -> Result<String, ConnectorError> {
    build_cell_update_statement(table, columns, primary_key_columns, request)
}

/// Renders one previewed `DELETE` per row, in execution order.
///
/// # Errors
///
/// Returns the same validation errors the executor would for this request.
pub fn preview_row_delete_sql(
    table: &str,
    columns: &[ColumnDescription],
    primary_key_columns: &[String],
    request: &RowDeleteRequest,
) -> Result<Vec<String>, ConnectorError> {
    build_row_delete_statements(table, columns, primary_key_columns, request)
}

fn resolve_sort(
    request: &TableBrowseRequest,
    columns: &[ColumnDescription],
) -> Result<Option<TableSort>, ConnectorError> {
    let Some(sort) = request.sort.as_ref().or(request.default_sort.as_ref()) else {
        return Ok(None);
    };
    require_column(columns, &sort.column)?;
    Ok(Some(sort.clone()))
}

/// Builds one bounded browse query. `rowid` is the final sort key, so rows with
/// equal sort values keep a stable order across pages.
fn browse_page_sql(
    table: &str,
    columns: &[ColumnDescription],
    request: &TableBrowseRequest,
    sort: Option<&TableSort>,
) -> Result<String, ConnectorError> {
    let filter_clause = where_clause(columns, &request.filters)?;
    let order_clause = match sort {
        Some(sort) => format!(
            "ORDER BY {} {}, rowid",
            quote_identifier(&sort.column),
            sort_direction_keyword(sort.direction)
        ),
        None => "ORDER BY rowid".to_owned(),
    };
    // Fetch one extra row so the caller can tell whether another page exists.
    let limit = request.page_size.saturating_add(1);
    Ok(format!(
        "SELECT * FROM {}{filter_clause} {order_clause} LIMIT {limit} OFFSET {}",
        quote_identifier(table),
        request.offset
    ))
}

fn sort_direction_keyword(direction: SortDirection) -> &'static str {
    match direction {
        SortDirection::Ascending => "ASC",
        SortDirection::Descending => "DESC",
    }
}

fn where_clause(
    columns: &[ColumnDescription],
    filters: &[TableFilter],
) -> Result<String, ConnectorError> {
    if filters.is_empty() {
        return Ok(String::new());
    }
    let predicates = filters
        .iter()
        .map(|filter| {
            require_column(columns, &filter.column)?;
            filter_predicate(filter, &quote_identifier(&filter.column))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!(" WHERE {}", predicates.join(" AND ")))
}

/// Builds one predicate with inlined literals. Regex and JSON operators need
/// `MySQL` functions, so they are rejected rather than approximated.
fn filter_predicate(filter: &TableFilter, quoted: &str) -> Result<String, ConnectorError> {
    let value = filter.value.as_deref().unwrap_or_default();
    let predicate = match filter.operator {
        FilterOperator::Contains => {
            like_predicate(quoted, &format!("%{}%", escape_like(value)), false)?
        }
        FilterOperator::DoesNotContain => {
            like_predicate(quoted, &format!("%{}%", escape_like(value)), true)?
        }
        FilterOperator::StartsWith => {
            like_predicate(quoted, &format!("{}%", escape_like(value)), false)?
        }
        FilterOperator::DoesNotStartWith => {
            like_predicate(quoted, &format!("{}%", escape_like(value)), true)?
        }
        FilterOperator::EndsWith => {
            like_predicate(quoted, &format!("%{}", escape_like(value)), false)?
        }
        FilterOperator::DoesNotEndWith => {
            like_predicate(quoted, &format!("%{}", escape_like(value)), true)?
        }
        FilterOperator::Equal => format!("{quoted} = {}", sql_string_literal(value)?),
        FilterOperator::NotEqual => format!("{quoted} <> {}", sql_string_literal(value)?),
        FilterOperator::GreaterThan => format!("{quoted} > {}", sql_string_literal(value)?),
        FilterOperator::GreaterOrEqual => format!("{quoted} >= {}", sql_string_literal(value)?),
        FilterOperator::LessThan => format!("{quoted} < {}", sql_string_literal(value)?),
        FilterOperator::LessOrEqual => format!("{quoted} <= {}", sql_string_literal(value)?),
        FilterOperator::Between | FilterOperator::NotBetween => {
            let negation = if filter.operator == FilterOperator::Between {
                ""
            } else {
                "NOT "
            };
            let second = filter.second_value.as_deref().unwrap_or_default();
            format!(
                "{quoted} {negation}BETWEEN {} AND {}",
                sql_string_literal(value)?,
                sql_string_literal(second)?
            )
        }
        FilterOperator::In | FilterOperator::NotIn => {
            in_list_predicate(filter.operator, quoted, value)?
        }
        FilterOperator::IsEmpty => format!("CAST({quoted} AS TEXT) = ''"),
        FilterOperator::IsNotEmpty => format!("CAST({quoted} AS TEXT) <> ''"),
        FilterOperator::IsTrue => format!("{quoted} IS TRUE"),
        FilterOperator::IsFalse => format!("{quoted} IS FALSE"),
        FilterOperator::IsNull => format!("{quoted} IS NULL"),
        FilterOperator::IsNotNull => format!("{quoted} IS NOT NULL"),
        FilterOperator::MatchesRegex
        | FilterOperator::DoesNotMatchRegex
        | FilterOperator::JsonContains
        | FilterOperator::JsonDoesNotContain
        | FilterOperator::HasJsonPath
        | FilterOperator::DoesNotHaveJsonPath => return Err(ConnectorError::InvalidBrowseRequest),
    };
    Ok(predicate)
}

fn like_predicate(quoted: &str, pattern: &str, negated: bool) -> Result<String, ConnectorError> {
    let negation = if negated { "NOT " } else { "" };
    Ok(format!(
        "CAST({quoted} AS TEXT) {negation}LIKE {} ESCAPE '\\'",
        sql_string_literal(pattern)?
    ))
}

fn in_list_predicate(
    operator: FilterOperator,
    quoted: &str,
    value: &str,
) -> Result<String, ConnectorError> {
    let items = parse_in_list(value);
    if items.is_empty() {
        return Ok(if operator == FilterOperator::In {
            "1 = 0".to_owned()
        } else {
            "1 = 1".to_owned()
        });
    }
    let literals = items
        .iter()
        .map(|item| sql_string_literal(item))
        .collect::<Result<Vec<_>, _>>()?;
    let negation = if operator == FilterOperator::In {
        ""
    } else {
        "NOT "
    };
    Ok(format!("{quoted} {negation}IN ({})", literals.join(", ")))
}

fn primary_key_predicate(
    primary_key_columns: &[String],
    values: &[PrimaryKeyValue],
) -> Result<String, ConnectorError> {
    if primary_key_columns.is_empty() {
        return Err(ConnectorError::TableHasNoPrimaryKey);
    }
    if values.len() != primary_key_columns.len()
        || primary_key_columns
            .iter()
            .zip(values)
            .any(|(column, value)| *column != value.column)
    {
        return Err(ConnectorError::InvalidBrowseRequest);
    }
    values
        .iter()
        .map(|value| {
            Ok(format!(
                "{} = {}",
                quote_identifier(&value.column),
                sql_string_literal(&value.value)?
            ))
        })
        .collect::<Result<Vec<_>, ConnectorError>>()
        .map(|predicates| predicates.join(" AND "))
}

fn row_cells(row: &D1Row, columns: &[ColumnDescription]) -> Vec<TableCellValue> {
    columns
        .iter()
        .map(|column| {
            row.get(&column.name)
                .map_or(TableCellValue::Null, cell_value)
        })
        .collect()
}

fn cell_value(value: &Value) -> TableCellValue {
    match value {
        Value::Null => TableCellValue::Null,
        Value::Bool(boolean) => TableCellValue::Boolean(*boolean),
        Value::Number(number) => number
            .as_i64()
            .map(TableCellValue::SignedInteger)
            .or_else(|| number.as_u64().map(TableCellValue::UnsignedInteger))
            .or_else(|| number.as_f64().map(TableCellValue::FloatingPoint))
            .unwrap_or(TableCellValue::Null),
        Value::String(text) => {
            let (value, truncated) = text_preview(text);
            TableCellValue::Text { value, truncated }
        }
        structured => {
            let (value, truncated) = text_preview(&structured.to_string());
            TableCellValue::Json { value, truncated }
        }
    }
}

/// Cuts text to the preview length on a character boundary.
fn text_preview(text: &str) -> (String, bool) {
    match text.char_indices().nth(D1_TEXT_PREVIEW_CHARS) {
        Some((cut, _)) => (text[..cut].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// Full-value read for the inspector. Refuses values past the cell limit.
fn cell_text(value: &Value) -> Result<Option<String>, ConnectorError> {
    let text = match value {
        Value::Null => return Ok(None),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.len() > MAX_CELL_UPDATE_VALUE_BYTES as usize {
        return Err(ConnectorError::BoundExceeded {
            kind: "cell value",
            maximum: MAX_CELL_UPDATE_VALUE_BYTES,
        });
    }
    Ok(Some(text))
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Shape rules that apply to every statement: bounded size, no NUL bytes, one
/// statement, and a leading `SELECT` or `WITH`.
fn validate_statement_shape(sql: &str) -> Result<(), ConnectorError> {
    if sql.len() > D1_SQL_BYTES_MAX as usize || sql.contains('\0') {
        return Err(ConnectorError::InvalidQuery);
    }
    let statement = sql.trim().trim_end_matches(';').trim_end();
    if has_unquoted_semicolon_or_open_quote(statement) {
        return Err(ConnectorError::InvalidQuery);
    }
    let leading_keyword = statement
        .split(|character: char| !character.is_ascii_alphabetic())
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if leading_keyword != "select" && leading_keyword != "with" {
        return Err(ConnectorError::InvalidQuery);
    }
    Ok(())
}

/// Validates user SQL before it runs. Shape rules plus the write-keyword scan
/// shared with the `MySQL` connector, so a write is refused client-side even if
/// the account behind wrangler could perform it.
fn validate_read_only_query(sql: &str) -> Result<(), ConnectorError> {
    validate_statement_shape(sql)?;
    let statement = sql.trim().trim_end_matches(';').trim_end();
    if query_may_write(statement) || d1_write_keyword_anywhere(statement) {
        return Err(ConnectorError::InvalidQuery);
    }
    Ok(())
}

/// D1 runs `SQLite`, where a data-modifying `CTE` can write from inside parentheses.
/// The shared `MySQL` scan only considers depth-zero statements, so add a strict
/// token scan here: quoted text and comments are ignored, but any write keyword
/// anywhere in a `WITH` statement refuses the query.
fn d1_write_keyword_anywhere(sql: &str) -> bool {
    const WRITE_WORDS: [&str; 12] = [
        "insert", "update", "delete", "replace", "create", "drop", "alter", "truncate", "attach",
        "detach", "vacuum", "reindex",
    ];
    let bytes = sql.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut line_comment = false;
    let mut block_comment = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if line_comment {
            if byte == b'\n' {
                line_comment = false;
            }
            index += 1;
            continue;
        }
        if block_comment {
            if byte == b'*' && bytes.get(index + 1) == Some(&b'/') {
                block_comment = false;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if let Some(mark) = quote {
            if byte == mark {
                if bytes.get(index + 1) == Some(&mark) {
                    index += 2;
                    continue;
                }
                quote = None;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' | b'`' => quote = Some(byte),
            b'-' if bytes.get(index + 1) == Some(&b'-') => {
                line_comment = true;
                index += 2;
                continue;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                block_comment = true;
                index += 2;
                continue;
            }
            _ if byte.is_ascii_alphabetic() => {
                let start = index;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let word = &sql[start..index];
                if WRITE_WORDS
                    .iter()
                    .any(|write| word.eq_ignore_ascii_case(write))
                {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    false
}

/// True when a `;` appears outside quotes and comments, or when a quote is never
/// closed. Either one means the input may hold more than one statement.
fn has_unquoted_semicolon_or_open_quote(sql: &str) -> bool {
    let mut characters = sql.chars().peekable();
    let mut closing_quote: Option<char> = None;
    while let Some(character) = characters.next() {
        if let Some(expected) = closing_quote {
            if character == expected {
                closing_quote = None;
            }
            continue;
        }
        match character {
            ';' => return true,
            '-' if characters.peek() == Some(&'-') => {
                // SQLite ignores `--` comments, so a `;` or apostrophe inside one
                // must not change how the rest of the statement is read.
                characters.by_ref().find(|next| *next == '\n');
            }
            _ => closing_quote = closing_quote_for(character),
        }
    }
    closing_quote.is_some()
}

fn closing_quote_for(opening: char) -> Option<char> {
    match opening {
        '\'' | '"' | '`' => Some(opening),
        '[' => Some(']'),
        _ => None,
    }
}

fn validate_table_name(table: &str) -> Result<(), ConnectorError> {
    if table.is_empty() || table.len() > D1_IDENTIFIER_BYTES_MAX || table.contains('\0') {
        return Err(ConnectorError::InvalidIdentifier { kind: TABLE_KIND });
    }
    Ok(())
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// Escaped SQL string literal. Rejects NUL because it cannot pass through argv.
fn sql_string_literal(value: &str) -> Result<String, ConnectorError> {
    if value.contains('\0') {
        return Err(ConnectorError::InvalidBrowseRequest);
    }
    Ok(sql_string_literal_unchecked(value))
}

fn sql_string_literal_unchecked(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_column(name: &str) -> ColumnDescription {
        ColumnDescription {
            name: name.to_owned(),
            data_type: "TEXT".to_owned(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        }
    }

    fn browse_request() -> TableBrowseRequest {
        TableBrowseRequest {
            offset: 0,
            page_size: 25,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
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

    fn unreachable_explorer() -> D1Explorer {
        D1Explorer::new("/nonexistent/wrangler-for-tests", "shop1-prod", None)
    }

    fn parse_rows(json: &str) -> Result<Vec<D1Row>, ConnectorError> {
        parse_execute_output(json)
    }

    #[test]
    fn parse_execute_output_returns_first_statement_rows() {
        let rows = parse_rows(
            r#"[{"results":[{"name":"shops"},{"name":"customers"}],"success":true,"meta":{}}]"#,
        )
        .expect("valid wrangler output");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "shops");
    }

    #[test]
    fn parse_execute_output_keeps_column_order_from_wrangler() {
        let rows = parse_rows(r#"[{"results":[{"zeta":1,"alpha":2,"mid":3}],"success":true}]"#)
            .expect("valid wrangler output");

        let keys: Vec<&String> = rows[0].keys().collect();
        assert_eq!(keys, ["zeta", "alpha", "mid"]);
    }

    #[test]
    fn parse_execute_output_accepts_an_empty_result_set() {
        let rows = parse_rows(r#"[{"results":[],"success":true}]"#).expect("empty results");

        assert!(rows.is_empty());
    }

    #[test]
    fn parse_execute_output_rejects_a_failed_statement() {
        let error = parse_rows(r#"[{"results":[],"success":false}]"#).expect_err("must fail");

        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 execute"
            }
        ));
    }

    #[test]
    fn parse_execute_output_rejects_non_json_and_empty_arrays() {
        assert!(matches!(
            parse_rows("⛅️ wrangler banner").expect_err("banner is not JSON"),
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
        assert!(matches!(
            parse_rows("[]").expect_err("no statement"),
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
    }

    #[test]
    fn column_from_row_maps_pragma_fields() {
        let row =
            serde_json::from_str::<D1Row>(r#"{"name":"id","type":"INTEGER","not_null":1,"pk":1}"#)
                .expect("row json");

        let column = column_from_row(&row).expect("column");

        assert_eq!(
            column,
            D1Column {
                name: "id".to_owned(),
                declared_type: "INTEGER".to_owned(),
                not_null: true,
                primary_key_position: 1,
            }
        );
    }

    #[test]
    fn primary_key_names_follow_key_position_not_column_order() {
        let column = |name: &str, position: u32| D1Column {
            name: name.to_owned(),
            declared_type: "TEXT".to_owned(),
            not_null: false,
            primary_key_position: position,
        };
        let columns = [column("b", 2), column("note", 0), column("a", 1)];

        assert_eq!(primary_key_names(&columns), ["a", "b"]);
    }

    #[test]
    fn list_tables_sql_hides_sqlite_and_cloudflare_internal_tables_and_caps_rows() {
        assert!(LIST_TABLES_SQL.contains("'sqlite_'"));
        assert!(LIST_TABLES_SQL.contains("'_cf_'"));
        assert!(list_tables_sql().ends_with(&format!("LIMIT {}", D1_CATALOG_TABLES_MAX + 1)));
    }

    #[test]
    fn describe_table_sql_escapes_the_table_literal() {
        assert_eq!(
            describe_table_sql("o'brien"),
            "SELECT name, type, \"notnull\" AS not_null, pk FROM pragma_table_info('o''brien') ORDER BY cid"
        );
    }

    #[test]
    fn browse_defaults_to_rowid_order_for_stable_pages() {
        let columns = [text_column("name")];

        let sql = browse_page_sql("shops", &columns, &browse_request(), None).expect("sql");

        assert_eq!(
            sql,
            "SELECT * FROM \"shops\" ORDER BY rowid LIMIT 26 OFFSET 0"
        );
    }

    #[test]
    fn browse_sort_keeps_rowid_as_tie_breaker() {
        let columns = [text_column("name")];
        let sort = TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Descending,
        };
        let request = TableBrowseRequest {
            offset: 50,
            ..browse_request()
        };

        let sql = browse_page_sql("shops", &columns, &request, Some(&sort)).expect("sql");

        assert_eq!(
            sql,
            "SELECT * FROM \"shops\" ORDER BY \"name\" DESC, rowid LIMIT 26 OFFSET 50"
        );
    }

    #[test]
    fn browse_rejects_sort_and_filter_columns_missing_from_the_table() {
        let columns = [text_column("name")];
        let bad_sort = TableSort {
            column: "missing".to_owned(),
            direction: SortDirection::Ascending,
        };
        let sort_request = TableBrowseRequest {
            sort: Some(bad_sort),
            ..browse_request()
        };
        let filter_request = TableBrowseRequest {
            filters: vec![filter("missing", FilterOperator::Equal, Some("x"))],
            ..browse_request()
        };

        assert!(matches!(
            resolve_sort(&sort_request, &columns).expect_err("unknown sort"),
            ConnectorError::InvalidBrowseRequest
        ));
        assert!(matches!(
            where_clause(&columns, &filter_request.filters).expect_err("unknown filter"),
            ConnectorError::InvalidBrowseRequest
        ));
    }

    #[test]
    fn filters_inline_escaped_literals_and_combine_with_and() {
        let columns = [text_column("name"), text_column("code")];
        let filters = vec![
            filter("name", FilterOperator::Equal, Some("o'brien")),
            filter("code", FilterOperator::IsNull, None),
        ];

        assert_eq!(
            where_clause(&columns, &filters).expect("where"),
            " WHERE \"name\" = 'o''brien' AND \"code\" IS NULL"
        );
    }

    #[test]
    fn text_operators_escape_like_wildcards() {
        assert_eq!(escape_like(r"50%_off\"), r"50\%\_off\\");
        assert_eq!(
            filter_predicate(
                &filter("name", FilterOperator::Contains, Some("50%")),
                "\"name\""
            )
            .expect("contains"),
            "CAST(\"name\" AS TEXT) LIKE '%50\\%%' ESCAPE '\\'"
        );
        assert_eq!(
            filter_predicate(
                &filter("name", FilterOperator::DoesNotEndWith, Some("ing")),
                "\"name\""
            )
            .expect("does not end with"),
            "CAST(\"name\" AS TEXT) NOT LIKE '%ing' ESCAPE '\\'"
        );
    }

    #[test]
    fn comparison_and_range_operators_render_expected_sql() {
        let quoted = "\"id\"";
        let mut between = filter("id", FilterOperator::NotBetween, Some("1"));
        between.second_value = Some("9".to_owned());

        assert_eq!(
            filter_predicate(
                &filter("id", FilterOperator::GreaterOrEqual, Some("3")),
                quoted
            )
            .expect("ge"),
            "\"id\" >= '3'"
        );
        assert_eq!(
            filter_predicate(&between, quoted).expect("not between"),
            "\"id\" NOT BETWEEN '1' AND '9'"
        );
        assert_eq!(
            filter_predicate(&filter("id", FilterOperator::IsEmpty, None), quoted).expect("empty"),
            "CAST(\"id\" AS TEXT) = ''"
        );
    }

    #[test]
    fn in_list_uses_the_shared_item_parser_and_escapes_each_item() {
        let quoted = "\"name\"";

        assert_eq!(
            filter_predicate(
                &filter("name", FilterOperator::In, Some("ada, o'brien")),
                quoted
            )
            .expect("in"),
            "\"name\" IN ('ada', 'o''brien')"
        );
        assert_eq!(
            filter_predicate(&filter("name", FilterOperator::NotIn, Some("")), quoted)
                .expect("empty not in"),
            "1 = 1"
        );
    }

    #[test]
    fn regex_and_json_operators_are_rejected_instead_of_approximated() {
        for operator in [
            FilterOperator::MatchesRegex,
            FilterOperator::DoesNotMatchRegex,
            FilterOperator::JsonContains,
            FilterOperator::JsonDoesNotContain,
            FilterOperator::HasJsonPath,
            FilterOperator::DoesNotHaveJsonPath,
        ] {
            assert!(
                matches!(
                    filter_predicate(&filter("c", operator, Some("x")), "\"c\"")
                        .expect_err("unsupported"),
                    ConnectorError::InvalidBrowseRequest
                ),
                "{operator:?} must be rejected"
            );
        }
    }

    #[test]
    fn literals_reject_nul_bytes() {
        assert!(matches!(
            sql_string_literal("a\0b").expect_err("nul"),
            ConnectorError::InvalidBrowseRequest
        ));
    }

    #[test]
    fn primary_key_predicate_requires_the_full_key_in_order() {
        let key = vec!["shop_id".to_owned(), "id".to_owned()];
        let value = |column: &str, value: &str| PrimaryKeyValue {
            column: column.to_owned(),
            value: value.to_owned(),
        };

        assert_eq!(
            primary_key_predicate(&key, &[value("shop_id", "1"), value("id", "7")])
                .expect("ordered key"),
            "\"shop_id\" = '1' AND \"id\" = '7'"
        );
        assert!(matches!(
            primary_key_predicate(&key, &[value("id", "7"), value("shop_id", "1")])
                .expect_err("reordered"),
            ConnectorError::InvalidBrowseRequest
        ));
        assert!(matches!(
            primary_key_predicate(&[], &[]).expect_err("no primary key"),
            ConnectorError::TableHasNoPrimaryKey
        ));
    }

    #[test]
    fn index_rows_group_columns_and_skip_expression_parts() {
        let row = |index: &str, column: Option<&str>, origin: &str| {
            let mut map = D1Row::new();
            map.insert("index_name".to_owned(), Value::from(index));
            map.insert("is_unique".to_owned(), Value::from(1));
            map.insert("origin".to_owned(), Value::from(origin));
            map.insert(
                "column_name".to_owned(),
                column.map_or(Value::Null, Value::from),
            );
            map
        };
        let rows = [
            row("ix_a", Some("a"), "c"),
            row("ix_a", Some("b"), "c"),
            row("ix_expr", None, "c"),
            row("pk_idx", Some("id"), "pk"),
        ];

        let indexes = group_index_rows(&rows).expect("indexes");

        assert_eq!(indexes.len(), 2);
        assert_eq!(indexes[0].columns, ["a", "b"]);
        assert!(indexes[0].is_unique);
        assert!(!indexes[0].is_primary);
        assert!(indexes[1].is_primary);
    }

    #[test]
    fn cell_values_map_json_types_and_bound_text_previews() {
        assert_eq!(cell_value(&Value::Null), TableCellValue::Null);
        assert_eq!(
            cell_value(&Value::from(7)),
            TableCellValue::SignedInteger(7)
        );
        assert_eq!(
            cell_value(&Value::from(2.5)),
            TableCellValue::FloatingPoint(2.5)
        );
        assert_eq!(
            cell_value(&Value::from("short")),
            TableCellValue::Text {
                value: "short".to_owned(),
                truncated: false,
            }
        );

        let long = "é".repeat(D1_TEXT_PREVIEW_CHARS + 5);
        let TableCellValue::Text { value, truncated } = cell_value(&Value::from(long)) else {
            panic!("expected text cell");
        };
        assert!(truncated);
        assert_eq!(value.chars().count(), D1_TEXT_PREVIEW_CHARS);
    }

    #[test]
    fn structured_json_cells_are_tagged_as_json() {
        let cell = cell_value(&serde_json::json!({"k": 1}));

        assert_eq!(
            cell,
            TableCellValue::Json {
                value: "{\"k\":1}".to_owned(),
                truncated: false,
            }
        );
    }

    #[test]
    fn full_cell_reads_refuse_values_past_the_cell_limit() {
        let oversized = "x".repeat(MAX_CELL_UPDATE_VALUE_BYTES as usize + 1);

        assert!(matches!(
            cell_text(&Value::from(oversized)).expect_err("too large"),
            ConnectorError::BoundExceeded {
                kind: "cell value",
                ..
            }
        ));
        assert_eq!(cell_text(&Value::Null).expect("null"), None);
    }

    #[test]
    fn create_table_sql_is_read_only_and_escapes_the_name() {
        let literal = sql_string_literal("o'brien").expect("literal");

        assert_eq!(literal, "'o''brien'");
        assert!(validate_statement_shape(&format!(
            "SELECT sql FROM sqlite_master WHERE name = {literal}"
        ))
        .is_ok());
    }

    #[test]
    fn read_only_query_accepts_select_and_with() {
        assert!(validate_read_only_query("SELECT id FROM shops").is_ok());
        assert!(validate_read_only_query("  select 1;  ").is_ok());
        assert!(validate_read_only_query("WITH c AS (SELECT 1 AS x) SELECT x FROM c").is_ok());
        assert!(validate_read_only_query("SELECT(1)").is_ok());
    }

    #[test]
    fn data_modifying_ctes_are_refused_for_d1_read_only_profiles() {
        assert!(validate_read_only_query(
            "WITH d AS (DELETE FROM shops RETURNING *) SELECT * FROM d"
        )
        .is_err());
        assert!(validate_read_only_query(
            "WITH u AS (UPDATE shops SET name='x' RETURNING *) SELECT * FROM u"
        )
        .is_err());
        // Write-looking words inside literals and comments remain harmless.
        assert!(validate_read_only_query("SELECT 'DELETE FROM shops' AS note").is_ok());
        assert!(validate_read_only_query("SELECT 1 -- DELETE FROM shops").is_ok());
    }

    #[test]
    fn semicolons_and_comments_inside_quotes_or_comments_are_not_statement_breaks() {
        for sql in [
            "SELECT 'a;b' AS x FROM shops",
            "SELECT \"a;b\" FROM shops",
            "SELECT 'it''s; still one' FROM shops",
            "SELECT `odd;name` FROM shops",
            "SELECT [odd;name] FROM shops",
            "SELECT 1 -- don't end here",
            "SELECT 1 -- note; with a semicolon\nFROM shops",
        ] {
            assert!(
                validate_read_only_query(sql).is_ok(),
                "expected {sql:?} to be accepted"
            );
        }
    }

    #[test]
    fn read_only_query_rejects_writes_and_other_statements() {
        for sql in [
            "INSERT INTO shops (id) VALUES (1)",
            "UPDATE shops SET name = 'x'",
            "DELETE FROM shops",
            "DROP TABLE shops",
            "ALTER TABLE shops ADD COLUMN x TEXT",
            "CREATE TABLE evil (id INTEGER)",
            "REPLACE INTO shops (id) VALUES (1)",
            "ATTACH DATABASE 'x.db' AS other",
            "PRAGMA table_info(shops)",
            "VACUUM",
            "REINDEX shops",
            "BEGIN TRANSACTION",
            "WITH c AS (SELECT 1) DELETE FROM shops",
            "WITH c AS (SELECT 1) INSERT INTO shops SELECT * FROM c",
            "/* hi */ DELETE FROM shops",
            "-- hi\nDELETE FROM shops",
            "",
            "   ",
        ] {
            assert!(
                matches!(
                    validate_read_only_query(sql).expect_err(sql),
                    ConnectorError::InvalidQuery
                ),
                "expected {sql:?} to be rejected"
            );
        }
    }

    #[test]
    fn read_only_query_rejects_statement_breaks_hidden_by_quotes_or_comments() {
        for sql in [
            "SELECT 1; DELETE FROM shops",
            "SELECT 1 ; DROP TABLE shops ; ",
            "SELECT 1 -- note\n; DELETE FROM shops",
            "SELECT 'a'; UPDATE shops SET x = 1; --'",
            "SELECT 1 /* x */; DELETE FROM shops",
            "SELECT 'unterminated",
            "SELECT \"unterminated",
        ] {
            assert!(
                matches!(
                    validate_read_only_query(sql).expect_err(sql),
                    ConnectorError::InvalidQuery
                ),
                "expected {sql:?} to be rejected"
            );
        }
    }

    #[test]
    fn statement_shape_rejects_nul_bytes_and_oversized_sql() {
        assert!(matches!(
            validate_read_only_query("SELECT 'a\0b'").expect_err("nul"),
            ConnectorError::InvalidQuery
        ));
        let oversized = format!("SELECT '{}'", "x".repeat(D1_SQL_BYTES_MAX as usize));
        assert!(matches!(
            validate_read_only_query(&oversized).expect_err("oversized"),
            ConnectorError::InvalidQuery
        ));
    }

    #[test]
    fn locate_wrangler_prefers_the_configured_path_then_falls_back_to_path_lookup() {
        let configured = PathBuf::from("/opt/custom/wrangler");

        assert_eq!(
            locate_wrangler(Path::new("/nonexistent-home-for-tests"), Some(&configured)),
            configured
        );
        assert_eq!(
            locate_wrangler(Path::new("/nonexistent-home-for-tests"), None),
            PathBuf::from("wrangler")
        );
    }

    #[test]
    fn wrangler_candidates_check_bun_then_homebrew_then_usr_local() {
        assert_eq!(
            wrangler_candidates(Path::new("/Users/someone")),
            [
                PathBuf::from("/Users/someone/.bun/bin/wrangler"),
                PathBuf::from("/opt/homebrew/bin/wrangler"),
                PathBuf::from("/usr/local/bin/wrangler"),
            ]
        );
    }

    #[tokio::test]
    async fn missing_wrangler_binary_reports_a_connection_failure() {
        let error = unreachable_explorer()
            .test_connection()
            .await
            .expect_err("spawn must fail");

        assert!(matches!(
            error,
            ConnectorError::ConnectionFailed {
                operation: "d1 spawn"
            }
        ));
    }

    fn scratch_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("mydbms-d1-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn write_executable(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;

        fs::create_dir_all(path.parent().expect("parent dir")).expect("create dir");
        fs::write(path, body).expect("write script");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod script");
    }

    #[tokio::test]
    async fn wrangler_child_resolves_node_through_the_search_path() {
        let root = scratch_dir("search-path");
        let node_bin = root.join("node/bin");
        write_executable(&node_bin.join("node"), "#!/bin/sh\nexit 0\n");
        // Like the real shim, this only works when `node` resolves on the child PATH.
        // Checks the child's own PATH rather than `command -v node`: the test process
        // inherits a shell PATH that may already contain node, which would hide a regression.
        let wrangler = root.join("wrangler");
        write_executable(
            &wrangler,
            &format!(
                "#!/bin/sh\ncase \":$PATH:\" in *\":{}:\"*) ;; *) exit 127 ;; esac\n\
                 printf '[{{\"success\":true,\"results\":[]}}]'\n",
                node_bin.display()
            ),
        );
        let search_path =
            std::env::join_paths([node_bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                .expect("join search path");
        let explorer = D1Explorer::new(&wrangler, "shop1-prod", None).with_search_path(search_path);

        let rows = explorer
            .run_read_only("SELECT 1")
            .await
            .expect("wrangler child PATH includes the node directory");

        assert!(rows.is_empty());
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn wrangler_child_runs_in_the_working_directory() {
        let root = scratch_dir("working-dir");
        let work_dir = fs::canonicalize(&root).expect("canonical scratch dir");
        // Like the real wrangler, this fails when it is launched from the filesystem root,
        // which is where a Finder-launched app starts.
        let wrangler = root.join("wrangler");
        write_executable(
            &wrangler,
            &format!(
                "#!/bin/sh\n[ \"$(pwd -P)\" = \"{}\" ] || exit 1\n\
                 printf '[{{\"success\":true,\"results\":[]}}]'\n",
                work_dir.display()
            ),
        );
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_working_dir(work_dir.clone());

        let rows = explorer
            .run_read_only("SELECT 1")
            .await
            .expect("wrangler child runs in the working directory");

        assert!(rows.is_empty());
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[test]
    fn nvm_default_node_is_preferred_then_the_highest_installed_version() {
        let home = scratch_dir("nvm-default");
        let nvm = home.join(".nvm");
        let node_v20 = nvm.join("versions/node/v20.1.0/bin");
        let node_v22 = nvm.join("versions/node/v22.0.0/bin");
        write_executable(&node_v20.join("node"), "#!/bin/sh\n");
        write_executable(&node_v22.join("node"), "#!/bin/sh\n");
        fs::create_dir_all(nvm.join("alias")).expect("alias dir");

        fs::write(nvm.join("alias/default"), "v20.1.0\n").expect("write alias");
        assert_eq!(nvm_node_bin_dir(&home), Some(node_v20.clone()));

        // An alias naming a version that is not installed falls back to the highest one.
        fs::write(nvm.join("alias/default"), "v18.0.0\n").expect("write alias");
        assert_eq!(nvm_node_bin_dir(&home), Some(node_v22.clone()));
        assert!(d1_search_path(&home)
            .to_string_lossy()
            .starts_with(&node_v22.to_string_lossy().into_owned()));

        fs::remove_dir_all(&home).expect("remove scratch dir");
    }

    #[test]
    fn volta_and_bun_shim_dirs_extend_the_child_search_path() {
        let home = scratch_dir("shim-dirs");
        let volta = home.join(".volta/bin");
        let bun = home.join(".bun/bin");
        fs::create_dir_all(&volta).expect("write volta dir");
        fs::create_dir_all(&bun).expect("write bun dir");

        let path = d1_search_path(&home).to_string_lossy().into_owned();

        assert!(path.contains(&volta.to_string_lossy().into_owned()));
        assert!(path.contains(&bun.to_string_lossy().into_owned()));
        // A mount without the shim dirs still yields a usable fallback path.
        let bare = scratch_dir("no-shims");
        assert!(d1_search_path(&bare).to_string_lossy().contains("/usr/bin"));

        fs::remove_dir_all(&home).expect("remove scratch dir");
        fs::remove_dir_all(&bare).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn failing_wrangler_exit_reports_a_database_failure() {
        let explorer = D1Explorer::new("/usr/bin/false", "shop1-prod", None);

        let error = explorer
            .count_rows(
                "shop1-prod",
                "shops",
                &[text_column("name")],
                &browse_request(),
            )
            .await
            .expect_err("non-zero exit");

        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 execute"
            }
        ));
    }

    #[tokio::test]
    async fn writes_are_refused_before_wrangler_starts() {
        let explorer = unreachable_explorer();

        let error = explorer
            .execute_query(
                "shop1-prod",
                &QueryRequest {
                    sql: "DELETE FROM shops".to_owned(),
                    row_limit: 10,
                },
            )
            .await
            .expect_err("write must be refused");

        assert!(matches!(error, ConnectorError::InvalidQuery));
    }

    #[tokio::test]
    async fn read_only_d1_rejects_cell_and_row_writes_before_wrangler_starts() {
        // `D1Explorer::new` defaults to read-only, and this wrangler path can
        // never run, so a guard reaching the spawn would fail with 127 instead
        // of the expected policy error.
        let explorer = unreachable_explorer();
        let update = CellUpdateRequest {
            target_column: "name".to_owned(),
            primary_key_values: Vec::new(),
            new_value: Some("x".to_owned()),
        };
        let delete = RowDeleteRequest { rows: Vec::new() };

        assert!(matches!(
            explorer
                .update_cell("shop1-prod", "shops", &update)
                .await
                .expect_err("update"),
            ConnectorError::ReadOnly
        ));
        assert!(matches!(
            explorer
                .delete_rows("shop1-prod", "shops", &delete)
                .await
                .expect_err("delete"),
            ConnectorError::ReadOnly
        ));
    }

    /// A fake `wrangler` script keyed by the statement text it receives:
    /// describe requests (`pragma_table_info`) print the schema column rows and
    /// everything else is treated as a write. The schema rows are wrapped in
    /// the `--json` statement envelope here, so callers pass the raw
    /// `pragma_table_info` column array. Each invocation's arguments are
    /// appended beyond the capture file so tests can audit the exact wrangler
    /// command line, including the write-only `--yes` flag.
    fn write_fake_wrangler(wrangler: &Path, schema_columns: &str, write_payload: &str) -> PathBuf {
        let capture = wrangler.with_extension("capture");
        let schema_payload =
            format!(r#"[{{"results":{schema_columns},"success":true,"meta":{{}}}}]"#);
        let body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" >> '{}'\n\
             PREV=; SQL=\n\
             for ARG in \"$@\"; do case \"$PREV\" in --command) SQL=\"$ARG\" ;; esac; PREV=\"$ARG\"; done\n\
             case \"$SQL\" in *pragma_table_info*) printf '%s' '{}' ;; *) printf '%s' '{}' ;; esac\n",
            capture.to_string_lossy().into_owned(),
            schema_payload.replace('\'', "'\\''"),
            write_payload.replace('\'', "'\\''"),
        );
        write_executable(wrangler, &body);
        capture
    }

    fn identity_column(name: &str) -> D1Column {
        D1Column {
            name: name.to_owned(),
            declared_type: "INTEGER".to_owned(),
            not_null: true,
            primary_key_position: 1,
        }
    }

    fn columns_with_descriptions(columns: &[D1Column]) -> Vec<ColumnDescription> {
        columns.iter().map(D1Column::to_description).collect()
    }

    fn read_capture(capture: &Path) -> String {
        fs::read_to_string(capture).expect("capture file written by the fake wrangler")
    }

    fn single_row_key(column: &str, value: &str) -> Vec<PrimaryKeyValue> {
        vec![PrimaryKeyValue {
            column: column.to_owned(),
            value: value.to_owned(),
        }]
    }

    #[tokio::test]
    async fn read_write_update_cell_runs_wrangler_with_sqlite_sql_and_yes_flag() {
        let root = scratch_dir("read-write-update");
        let wrangler = root.join("wrangler");
        let capture = write_fake_wrangler(
            &wrangler,
            r#"[{"name":"id","type":"INTEGER","not_null":1,"pk":1},{"name":"name","type":"TEXT","not_null":0,"pk":0}]"#,
            r#"[{"results":[],"success":true,"meta":{"changes":1,"duration":0}}]"#,
        );
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);

        explorer
            .update_cell(
                "shop1-prod",
                "shops",
                &CellUpdateRequest {
                    target_column: "name".to_owned(),
                    primary_key_values: single_row_key("id", "7"),
                    new_value: Some("first shop".to_owned()),
                },
            )
            .await
            .expect("read-write D1 update runs");

        let captured = read_capture(&capture);
        // The describe before the write is a plain remote read, and only the
        // write may carry `--yes`, so the order must be:
        // describe SQL < UPDATE SQL < the `--yes` flag.
        let describe_at = captured
            .find("pragma_table_info")
            .expect("describe invocation captured");
        let update_at = captured
            .find("UPDATE \"shops\" SET \"name\" = 'first shop' WHERE \"id\" = '7'")
            .expect("SQLite SQL captured");
        let yes_at = captured.find("\n--yes").expect("write carried --yes");
        assert!(describe_at < update_at && update_at < yes_at, "{captured}");
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn update_cell_fails_when_the_row_vanished_instead_of_guessing_success() {
        let root = scratch_dir("update-vanished");
        let wrangler = root.join("wrangler");
        let capture = write_fake_wrangler(
            &wrangler,
            r#"[{"name":"id","type":"INTEGER","not_null":1,"pk":1}]"#,
            r#"[{"results":null,"success":true,"meta":{"changes":0}}]"#,
        );
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);

        let error = explorer
            .update_cell_with_columns(
                "shop1-prod",
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: single_row_key("id", "999"),
                    new_value: Some("42".to_owned()),
                },
            )
            .await
            .expect_err("0-row update must not pass");

        assert_eq!(
            error,
            ConnectorError::RowCountMismatch {
                expected: 1,
                actual: 0
            }
        );
        let captured = read_capture(&capture);
        assert!(
            captured.contains("UPDATE \"shops\" SET \"id\" = '42' WHERE \"id\" = '999'"),
            "{captured}"
        );
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn delete_rows_runs_one_batch_of_exact_row_count_statements() {
        let root = scratch_dir("delete-batch");
        let wrangler = root.join("wrangler");
        let capture = write_fake_wrangler(
            &wrangler,
            r#"[{"name":"id","type":"INTEGER","not_null":1,"pk":1}]"#,
            r#"[{"results":null,"success":true,"meta":{"changes":1}},{"results":null,"success":true,"meta":{"changes":1}}]"#,
        );
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);

        let deleted = explorer
            .delete_rows_with_columns(
                "shop1-prod",
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "1"), single_row_key("id", "2")],
                },
            )
            .await
            .expect("both rows delete exactly once");

        assert_eq!(deleted, 2);
        // Both statements go out in ONE wrangler `--command` batch, separated
        // by semicolons, because D1 executes a batch as one transaction.
        let captured = read_capture(&capture);
        assert!(
            captured.contains(
                "DELETE FROM \"shops\" WHERE \"id\" = '1'; DELETE FROM \"shops\" WHERE \"id\" = '2'"
            ),
            "{captured}"
        );
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn delete_batch_shape_disagreement_is_rejected_not_half_applied() {
        let root = scratch_dir("delete-shape");
        let wrangler = root.join("wrangler");
        write_fake_wrangler(
            &wrangler,
            r#"[{"name":"id","type":"INTEGER","not_null":1,"pk":1}]"#,
            r#"[{"results":null,"success":true,"meta":{"changes":1}}]"#,
        );
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);

        let error = explorer
            .delete_rows_with_columns(
                "shop1-prod",
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "1"), single_row_key("id", "2")],
                },
            )
            .await
            .expect_err("fewer statements than requested rows is a parse error");

        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn failed_write_statement_reports_the_statement_failure() {
        let root = scratch_dir("delete-failed");
        let wrangler = root.join("wrangler");
        write_fake_wrangler(
            &wrangler,
            r#"[{"name":"id","type":"INTEGER","not_null":1,"pk":1}]"#,
            r#"[{"results":null,"success":false}]"#,
        );
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);

        let error = explorer
            .delete_rows_with_columns(
                "shop1-prod",
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "1")],
                },
            )
            .await
            .expect_err("a failing statement must fail the call");

        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 row delete"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[test]
    fn d1_update_preview_matches_the_executed_sqlite_sql() {
        let columns = columns_with_descriptions(&[identity_column("id"), identity_column("note")]);

        let with_value = preview_cell_update_sql(
            "shops",
            columns.as_slice(),
            &["id".to_owned()],
            &CellUpdateRequest {
                target_column: "note".to_owned(),
                primary_key_values: single_row_key("id", "7"),
                new_value: Some("o'brien".to_owned()),
            },
        )
        .expect("preview");
        assert_eq!(
            with_value,
            "UPDATE \"shops\" SET \"note\" = 'o''brien' WHERE \"id\" = '7'"
        );

        let into_null = preview_cell_update_sql(
            "shops",
            columns.as_slice(),
            &["id".to_owned()],
            &CellUpdateRequest {
                target_column: "note".to_owned(),
                primary_key_values: single_row_key("id", "7"),
                new_value: None,
            },
        )
        .expect("null preview");
        assert_eq!(
            into_null,
            "UPDATE \"shops\" SET \"note\" = NULL WHERE \"id\" = '7'"
        );
    }

    #[test]
    fn d1_delete_previews_render_one_sqlite_statement_per_row() {
        let columns = columns_with_descriptions(&[identity_column("id")]);

        let statements = preview_row_delete_sql(
            "shops",
            columns.as_slice(),
            &["id".to_owned()],
            &RowDeleteRequest {
                rows: vec![single_row_key("id", "1"), single_row_key("id", "o'brien")],
            },
        )
        .expect("previews");

        assert_eq!(
            statements,
            vec![
                "DELETE FROM \"shops\" WHERE \"id\" = '1'".to_owned(),
                "DELETE FROM \"shops\" WHERE \"id\" = 'o''brien'".to_owned(),
            ]
        );
    }

    #[test]
    fn d1_writes_reject_unknown_targets_missing_keys_and_oversized_values() {
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let known_key = single_row_key("id", "7");

        assert!(matches!(
            preview_cell_update_sql(
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "missing".to_owned(),
                    primary_key_values: known_key.clone(),
                    new_value: None,
                },
            )
            .expect_err("unknown target"),
            ConnectorError::InvalidCellUpdate
        ));
        assert!(matches!(
            preview_cell_update_sql(
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: single_row_key("wrong", "7"),
                    new_value: None,
                },
            )
            .expect_err("key mismatch"),
            ConnectorError::InvalidCellUpdate
        ));

        let oversized = "x".repeat(D1_SQL_BYTES_MAX as usize + 1);
        assert!(matches!(
            preview_cell_update_sql(
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: known_key,
                    new_value: Some(oversized),
                },
            )
            .expect_err("over the statement bound"),
            ConnectorError::BoundExceeded { .. }
        ));

        assert!(matches!(
            preview_row_delete_sql(
                "shops",
                columns.as_slice(),
                &["id".to_owned()],
                &RowDeleteRequest { rows: Vec::new() },
            )
            .expect_err("empty delete"),
            ConnectorError::InvalidRowDelete
        ));
    }

    #[tokio::test]
    async fn browse_validation_fails_before_wrangler_starts() {
        let explorer = unreachable_explorer();
        let request = TableBrowseRequest {
            page_size: MAX_PAGE_ROWS + 1,
            ..browse_request()
        };

        assert!(matches!(
            explorer
                .fetch_page_with_columns("shop1-prod", "shops", &[text_column("name")], &request)
                .await
                .expect_err("oversized page"),
            ConnectorError::BoundExceeded {
                kind: "page rows",
                ..
            }
        ));
        assert!(matches!(
            explorer
                .describe_table("other-db", "shops")
                .await
                .expect_err("wrong database"),
            ConnectorError::InvalidIdentifier { kind: "database" }
        ));
    }

    /// Live read-only check against a real D1 database through the local wrangler login.
    /// Run with: `MYDBMS_D1_DATABASE=<name-or-uuid> [MYDBMS_D1_WRANGLER=<path>]
    /// [MYDBMS_D1_ACCOUNT_ID=<id>] cargo test -p my-dbms-connectors --lib d1 -- --ignored`
    #[tokio::test]
    #[ignore = "live: needs wrangler login and MYDBMS_D1_DATABASE"]
    async fn live_d1_reads_tables_columns_counts_pages_and_indexes() {
        // Skips rather than failing so `make test-integration` (which runs every ignored test)
        // stays green when no D1 database is designated; the harness never targets D1 by default.
        let Ok(database) = std::env::var("MYDBMS_D1_DATABASE") else {
            eprintln!("skipping live D1 check: MYDBMS_D1_DATABASE is not set");
            return;
        };
        let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
        let wrangler = locate_wrangler(
            &home,
            std::env::var_os("MYDBMS_D1_WRANGLER")
                .map(PathBuf::from)
                .as_deref(),
        );
        let account_id = std::env::var("MYDBMS_D1_ACCOUNT_ID").ok();
        // Same child PATH the app uses, so this check fails if `node` cannot be found.
        let working_dir = d1_working_dir(&home);
        fs::create_dir_all(&working_dir).expect("wrangler working directory");
        let explorer = D1Explorer::new(wrangler, database.clone(), account_id)
            .with_search_path(d1_search_path(&home))
            .with_working_dir(working_dir);

        explorer.test_connection().await.expect("connection");
        let tables = explorer.list_tables(&database).await.expect("list tables");
        let first = tables.items.first().expect("at least one user table");
        let columns = explorer
            .describe_table(&database, &first.0)
            .await
            .expect("describe");
        let request = TableBrowseRequest {
            offset: 0,
            page_size: 1,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        };
        let count = explorer
            .count_rows(&database, &first.0, &columns, &request)
            .await
            .expect("count");
        let page = explorer
            .fetch_page_with_columns(&database, &first.0, &columns, &request)
            .await
            .expect("page");
        let overview = explorer
            .table_overview(&database, &first.0)
            .await
            .expect("overview");

        assert!(!columns.is_empty());
        assert!(page.rows.len() <= 1);
        assert!(count.value >= page.rows.len() as u64);
        assert_eq!(overview.columns.len(), columns.len());
    }

    // ---- Coverage-focused unit tests -------------------------------------

    fn rows_payload(rows: &[serde_json::Value]) -> String {
        format!(
            r#"[{{"results":{},"success":true,"meta":{{}}}}]"#,
            serde_json::Value::Array(rows.to_vec())
        )
    }

    /// Fake wrangler that answers by matching substrings of the `--command` SQL.
    /// Payloads are written to files so JSON never has to survive shell quoting.
    fn write_scripted_wrangler(wrangler: &Path, responses: &[(String, String)]) -> PathBuf {
        let root = wrangler.parent().expect("wrangler parent");
        let capture = wrangler.with_extension("capture");
        let mut arms = String::new();
        for (index, (needle, payload)) in responses.iter().enumerate() {
            let payload_path = root.join(format!("payload-{index}.json"));
            fs::write(&payload_path, payload).expect("write scripted payload");
            std::fmt::Write::write_fmt(
                &mut arms,
                format_args!("  *'{needle}'*) cat '{}' ;;\n", payload_path.display()),
            )
            .expect("write script arm");
        }
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n\
             PREV=; SQL=\n\
             for ARG in \"$@\"; do case \"$PREV\" in --command) SQL=\"$ARG\" ;; esac; PREV=\"$ARG\"; done\n\
             case \"$SQL\" in\n{}  *) printf '[]' ;;\nesac\n",
            capture.display(),
            arms
        );
        write_executable(wrangler, &body);
        capture
    }

    fn scripted_explorer(
        label: &str,
        responses: &[(String, String)],
    ) -> (PathBuf, D1Explorer, PathBuf) {
        let root = scratch_dir(label);
        let wrangler = root.join("wrangler");
        let capture = write_scripted_wrangler(&wrangler, responses);
        let explorer =
            D1Explorer::new(&wrangler, "shop1-prod", None).with_access_mode(AccessMode::ReadWrite);
        (root, explorer, capture)
    }

    fn response(needle: &str, payload: String) -> (String, String) {
        (needle.to_owned(), payload)
    }

    #[tokio::test]
    async fn catalog_helpers_filter_search_and_resolve_without_a_round_trip() {
        let explorer = unreachable_explorer();

        let all = explorer.list_databases(None, 10).await.expect("catalog");
        assert_eq!(all.items, [DatabaseName("shop1-prod".to_owned())]);
        assert!(!all.has_more);

        let matched = explorer
            .list_databases(Some("SHOP1"), 10)
            .await
            .expect("case-insensitive match");
        assert_eq!(matched.items.len(), 1);
        let unmatched = explorer
            .list_databases(Some("other"), 10)
            .await
            .expect("no match");
        assert!(unmatched.items.is_empty());
        let zero = explorer.list_databases(None, 0).await.expect("zero limit");
        assert!(zero.items.is_empty());

        assert_eq!(
            explorer
                .resolve_database("shop1-prod")
                .await
                .expect("resolve"),
            Some(DatabaseName("shop1-prod".to_owned()))
        );
        assert_eq!(
            explorer.resolve_database("other").await.expect("resolve"),
            None
        );
        assert_eq!(
            d1_working_dir(Path::new("/Users/test")),
            PathBuf::from("/Users/test/Library/Caches/MyDBMS/wrangler")
        );
    }

    #[tokio::test]
    async fn export_is_an_unsupported_operation_on_d1() {
        let error = unreachable_explorer()
            .fetch_export_page_with_columns(
                "shop1-prod",
                "shops",
                &[],
                &[],
                &TableExportRequest::default(),
            )
            .await
            .expect_err("export unsupported");
        assert!(matches!(
            error,
            ConnectorError::UnsupportedOperation {
                operation: "d1 export"
            }
        ));
    }

    #[test]
    fn columns_from_row_uses_wrangler_key_order() {
        let row = serde_json::from_str::<D1Row>(r#"{"z":1,"a":2}"#).expect("row");
        let columns = columns_from_row(&row);
        assert_eq!(
            columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert!(columns.iter().all(|c| c.nullable && c.data_type.is_empty()));
    }

    #[test]
    fn index_columns_sql_escapes_the_table_literal() {
        assert_eq!(
            index_columns_sql("o'brien"),
            "SELECT il.name AS index_name, il.\"unique\" AS is_unique, il.origin AS origin, \
             ii.name AS column_name \
             FROM pragma_index_list('o''brien') AS il \
             JOIN pragma_index_info(il.name) AS ii \
             ORDER BY il.name, ii.seqno"
        );
    }

    #[test]
    fn group_index_rows_rejects_rows_missing_required_fields() {
        let mut missing_name = D1Row::new();
        missing_name.insert("column_name".to_owned(), Value::from("a"));
        missing_name.insert("is_unique".to_owned(), Value::from(0));
        missing_name.insert("origin".to_owned(), Value::from("c"));
        assert!(matches!(
            group_index_rows(&[missing_name]).expect_err("no index name"),
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));

        let mut missing_unique = D1Row::new();
        missing_unique.insert("column_name".to_owned(), Value::from("a"));
        missing_unique.insert("index_name".to_owned(), Value::from("ix"));
        missing_unique.insert("origin".to_owned(), Value::from("c"));
        assert!(group_index_rows(&[missing_unique]).is_err());

        let mut missing_origin = D1Row::new();
        missing_origin.insert("column_name".to_owned(), Value::from("a"));
        missing_origin.insert("index_name".to_owned(), Value::from("ix"));
        missing_origin.insert("is_unique".to_owned(), Value::from(0));
        assert!(group_index_rows(&[missing_origin]).is_err());
    }

    #[test]
    fn column_guards_reject_empty_and_unknown_columns() {
        assert!(matches!(
            require_columns(&[]).expect_err("empty"),
            ConnectorError::TableHasNoColumns
        ));
        assert!(matches!(
            require_column(&[text_column("id")], "missing").expect_err("unknown"),
            ConnectorError::InvalidBrowseRequest
        ));
        assert!(require_column(&[text_column("id")], "id").is_ok());
    }

    #[test]
    fn identity_error_mapping_preserves_non_browse_errors() {
        assert_eq!(
            map_d1_identity_error(
                ConnectorError::TableHasNoPrimaryKey,
                ConnectorError::InvalidCellUpdate
            ),
            ConnectorError::TableHasNoPrimaryKey
        );
        assert_eq!(
            map_d1_identity_error(
                ConnectorError::InvalidBrowseRequest,
                ConnectorError::InvalidCellUpdate
            ),
            ConnectorError::InvalidCellUpdate
        );
    }

    #[test]
    fn resolve_sort_prefers_explicit_sort_then_default_sort() {
        let columns = [text_column("name")];
        let asc = TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Ascending,
        };
        let desc = TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Descending,
        };
        let default_only = TableBrowseRequest {
            default_sort: Some(asc.clone()),
            ..browse_request()
        };
        assert_eq!(
            resolve_sort(&default_only, &columns).expect("default"),
            Some(asc)
        );

        let both = TableBrowseRequest {
            sort: Some(desc.clone()),
            ..default_only
        };
        assert_eq!(resolve_sort(&both, &columns).expect("explicit"), Some(desc));
        assert_eq!(sort_direction_keyword(SortDirection::Ascending), "ASC");
        assert_eq!(sort_direction_keyword(SortDirection::Descending), "DESC");
    }

    #[test]
    fn remaining_filter_operators_render_expected_sql() {
        let quoted = "\"c\"";
        let f = |operator, value: Option<&str>| filter("c", operator, value);
        let between = TableFilter {
            second_value: Some("9".to_owned()),
            ..f(FilterOperator::Between, Some("1"))
        };
        let cases = [
            (f(FilterOperator::NotEqual, Some("x")), "\"c\" <> 'x'"),
            (f(FilterOperator::GreaterThan, Some("3")), "\"c\" > '3'"),
            (f(FilterOperator::LessThan, Some("3")), "\"c\" < '3'"),
            (f(FilterOperator::LessOrEqual, Some("3")), "\"c\" <= '3'"),
            (
                f(FilterOperator::StartsWith, Some("ab")),
                "CAST(\"c\" AS TEXT) LIKE 'ab%' ESCAPE '\\'",
            ),
            (
                f(FilterOperator::DoesNotStartWith, Some("ab")),
                "CAST(\"c\" AS TEXT) NOT LIKE 'ab%' ESCAPE '\\'",
            ),
            (
                f(FilterOperator::EndsWith, Some("ab")),
                "CAST(\"c\" AS TEXT) LIKE '%ab' ESCAPE '\\'",
            ),
            (
                f(FilterOperator::DoesNotContain, Some("ab")),
                "CAST(\"c\" AS TEXT) NOT LIKE '%ab%' ESCAPE '\\'",
            ),
            (between, "\"c\" BETWEEN '1' AND '9'"),
            (
                f(FilterOperator::IsNotEmpty, None),
                "CAST(\"c\" AS TEXT) <> ''",
            ),
            (f(FilterOperator::IsTrue, None), "\"c\" IS TRUE"),
            (f(FilterOperator::IsFalse, None), "\"c\" IS FALSE"),
            (f(FilterOperator::IsNotNull, None), "\"c\" IS NOT NULL"),
            (f(FilterOperator::In, Some("")), "1 = 0"),
            (
                f(FilterOperator::NotIn, Some("a, b")),
                "\"c\" NOT IN ('a', 'b')",
            ),
        ];
        for (filter, expected) in cases {
            assert_eq!(
                filter_predicate(&filter, quoted).expect("predicate"),
                expected,
                "{filter:?}"
            );
        }
    }

    #[test]
    fn primary_key_predicate_rejects_values_with_nul_bytes() {
        let key = vec!["id".to_owned()];
        let values = [PrimaryKeyValue {
            column: "id".to_owned(),
            value: "a\0b".to_owned(),
        }];
        assert!(matches!(
            primary_key_predicate(&key, &values).expect_err("nul"),
            ConnectorError::InvalidBrowseRequest
        ));
    }

    #[test]
    fn row_cells_default_missing_columns_to_null() {
        let row = serde_json::from_str::<D1Row>(r#"{"id":1}"#).expect("row");
        let cells = row_cells(&row, &[text_column("id"), text_column("missing")]);
        assert_eq!(
            cells,
            vec![TableCellValue::SignedInteger(1), TableCellValue::Null]
        );
    }

    #[test]
    fn cell_values_cover_booleans_and_unsigned_integers() {
        assert_eq!(
            cell_value(&Value::from(true)),
            TableCellValue::Boolean(true)
        );
        assert_eq!(
            cell_value(&Value::from(false)),
            TableCellValue::Boolean(false)
        );
        assert_eq!(
            cell_value(&Value::from(u64::MAX)),
            TableCellValue::UnsignedInteger(u64::MAX)
        );
    }

    #[test]
    fn cell_text_stringifies_non_string_values() {
        assert_eq!(
            cell_text(&Value::from(7)).expect("number"),
            Some("7".to_owned())
        );
        assert_eq!(
            cell_text(&Value::from(true)).expect("bool"),
            Some("true".to_owned())
        );
    }

    #[test]
    fn text_preview_keeps_values_at_the_boundary_intact() {
        let exact = "é".repeat(D1_TEXT_PREVIEW_CHARS);
        assert_eq!(text_preview(&exact), (exact.clone(), false));
        let one_over = format!("{exact}x");
        let (kept, truncated) = text_preview(&one_over);
        assert!(truncated);
        assert_eq!(kept, exact);
    }

    #[test]
    fn statement_guards_reject_bad_identifiers_nul_and_oversized_sql() {
        assert!(matches!(
            validate_table_name("").expect_err("empty"),
            ConnectorError::InvalidIdentifier { kind: "table" }
        ));
        assert!(matches!(
            validate_table_name(&"x".repeat(D1_IDENTIFIER_BYTES_MAX + 1)).expect_err("long"),
            ConnectorError::InvalidIdentifier { kind: "table" }
        ));
        assert!(validate_table_name(&"x".repeat(D1_IDENTIFIER_BYTES_MAX)).is_ok());
        assert!(matches!(
            validate_write_sql("SELECT a\0b").expect_err("nul"),
            ConnectorError::BoundExceeded {
                kind: "write statement",
                ..
            }
        ));
        let oversized = format!("SELECT '{}'", "x".repeat(D1_SQL_BYTES_MAX as usize));
        assert!(validate_write_sql(&oversized).is_err());
        assert!(validate_write_sql("SELECT 1").is_ok());
    }

    #[test]
    fn statement_output_guards_cover_failure_missing_and_wrong_change_counts() {
        for (payload, expected) in [
            (
                r#"[{"results":[],"success":false}]"#,
                ConnectorError::DatabaseOperation {
                    operation: "d1 cell update",
                },
            ),
            (
                r#"[{"results":[],"success":true,"meta":{}}]"#,
                parse_error(),
            ),
            (
                r#"[{"results":[],"success":true,"meta":{"changes":2}}]"#,
                ConnectorError::RowCountMismatch {
                    expected: 1,
                    actual: 2,
                },
            ),
        ] {
            let outputs = parse_statement_outputs(payload).expect("outputs");
            assert_eq!(
                require_statement_change(
                    outputs.into_iter().next().expect("one"),
                    "d1 cell update"
                )
                .expect_err("must fail"),
                expected
            );
        }
        assert!(matches!(
            parse_statement_outputs("{not json")
                .err()
                .expect("malformed"),
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
    }

    #[tokio::test]
    async fn guard_write_rejects_wrong_database_and_bad_table_with_read_write_access() {
        let explorer = unreachable_explorer().with_access_mode(AccessMode::ReadWrite);
        let request = CellUpdateRequest {
            target_column: "name".to_owned(),
            primary_key_values: single_row_key("id", "7"),
            new_value: Some("x".to_owned()),
        };
        assert!(matches!(
            explorer
                .update_cell_with_columns("other-db", "shops", &[], &[], &request)
                .await
                .expect_err("wrong database"),
            ConnectorError::InvalidIdentifier { kind: "database" }
        ));
        assert!(matches!(
            explorer
                .update_cell_with_columns("shop1-prod", "", &[], &[], &request)
                .await
                .expect_err("bad table"),
            ConnectorError::InvalidIdentifier { kind: "table" }
        ));
    }

    #[tokio::test]
    async fn describe_primary_key_returns_names_in_key_position_order() {
        let (root, explorer, _) = scripted_explorer(
            "describe-pk",
            &[response(
                "pragma_table_info",
                rows_payload(&[
                    serde_json::json!({"name":"b","type":"TEXT","not_null":0,"pk":2}),
                    serde_json::json!({"name":"a","type":"INTEGER","not_null":1,"pk":1}),
                ]),
            )],
        );

        let keys = explorer
            .describe_primary_key("shop1-prod", "shops")
            .await
            .expect("primary key");
        assert_eq!(keys, ["a", "b"]);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn table_overview_combines_columns_and_grouped_indexes() {
        let (root, explorer, _) = scripted_explorer(
            "overview",
            &[
                response(
                    "pragma_table_info",
                    rows_payload(&[
                        serde_json::json!({"name":"id","type":"INTEGER","not_null":1,"pk":1}),
                        serde_json::json!({"name":"name","type":"TEXT","not_null":0,"pk":0}),
                    ]),
                ),
                response(
                    "pragma_index_list",
                    rows_payload(&[
                        serde_json::json!({"index_name":"ix_name","is_unique":1,"origin":"c","column_name":"name"}),
                        serde_json::json!({"index_name":"pk_auto","is_unique":1,"origin":"pk","column_name":"id"}),
                    ]),
                ),
            ],
        );

        let overview = explorer
            .table_overview("shop1-prod", "shops")
            .await
            .expect("overview");
        assert_eq!(overview.columns.len(), 2);
        assert_eq!(overview.columns[0].column_key, "PRI");
        assert_eq!(overview.columns[1].column_key, "");
        assert_eq!(overview.indexes.len(), 2);
        assert_eq!(overview.indexes[0].columns, ["name"]);
        assert!(overview.indexes[0].is_unique);
        assert!(overview.indexes[1].is_primary);
        assert_eq!(overview.stats.engine.as_deref(), Some("SQLite"));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn table_overview_rejects_a_table_with_no_columns() {
        let (root, explorer, _) = scripted_explorer(
            "overview-empty",
            &[response("pragma_table_info", rows_payload(&[]))],
        );
        assert!(matches!(
            explorer
                .table_overview("shop1-prod", "shops")
                .await
                .expect_err("no columns"),
            ConnectorError::TableHasNoColumns
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn buffered_query_honours_the_display_cap_and_the_hard_ceiling() {
        let payload = rows_payload(&[
            serde_json::json!({"a":1,"b":"one"}),
            serde_json::json!({"a":2,"b":"two"}),
            serde_json::json!({"a":3,"b":"three"}),
        ]);
        let (root, explorer, _) =
            scripted_explorer("buffered", &[response("FROM widgets", payload)]);
        let request = QueryRequest {
            sql: "SELECT a, b FROM widgets".to_owned(),
            row_limit: 10,
        };

        let page = explorer
            .execute_query_buffered("shop1-prod", &request, 2)
            .await
            .expect("buffered page");
        assert_eq!(page.page_size, 2);
        assert_eq!(page.rows.len(), 2);
        assert!(page.has_more);
        assert_eq!(page.columns.len(), 2);

        let ceiling = explorer
            .execute_query_buffered("shop1-prod", &request, u32::MAX)
            .await
            .expect("bounded cap");
        assert_eq!(ceiling.page_size, MAX_QUERY_CONTINUATION_ROWS);
        assert!(!ceiling.has_more);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn list_tables_caps_the_catalog_and_signals_has_more() {
        let names: Vec<serde_json::Value> = (0..=D1_CATALOG_TABLES_MAX)
            .map(|i| serde_json::json!({"name": format!("t{i:04}")}))
            .collect();
        let (root, explorer, _) = scripted_explorer(
            "list-tables",
            &[response("LIMIT 501", rows_payload(&names))],
        );

        let catalog = explorer.list_tables("shop1-prod").await.expect("catalog");
        assert_eq!(catalog.items.len(), D1_CATALOG_TABLES_MAX);
        assert!(catalog.has_more);
        assert_eq!(catalog.items[0].0, "t0000");
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn fetch_page_with_columns_applies_filter_sort_and_has_more() {
        let (root, explorer, capture) = scripted_explorer(
            "fetch-page",
            &[response(
                "SELECT * FROM",
                rows_payload(&[
                    serde_json::json!({"name":"a"}),
                    serde_json::json!({"name":"b"}),
                ]),
            )],
        );
        let sort = TableSort {
            column: "name".to_owned(),
            direction: SortDirection::Ascending,
        };
        let request = TableBrowseRequest {
            offset: 5,
            page_size: 1,
            filters: vec![filter("name", FilterOperator::Equal, Some("a"))],
            sort: Some(sort.clone()),
            default_sort: None,
        };

        let page = explorer
            .fetch_page_with_columns("shop1-prod", "shops", &[text_column("name")], &request)
            .await
            .expect("page");
        assert_eq!(page.rows.len(), 1);
        assert!(page.has_more);
        assert_eq!(page.offset, 5);
        assert_eq!(page.effective_sort, Some(sort));

        let sql = read_capture(&capture);
        assert!(sql.contains("WHERE \"name\" = 'a'"), "{sql}");
        assert!(sql.contains("ORDER BY \"name\" ASC, rowid"), "{sql}");
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn fetch_page_uses_described_columns_from_the_schema_call() {
        let (root, explorer, _) = scripted_explorer(
            "fetch-page-simple",
            &[
                response(
                    "pragma_table_info",
                    rows_payload(&[
                        serde_json::json!({"name":"id","type":"INTEGER","not_null":1,"pk":1}),
                    ]),
                ),
                response(
                    "SELECT * FROM",
                    rows_payload(&[serde_json::json!({"id":1})]),
                ),
            ],
        );

        let page = explorer
            .fetch_page("shop1-prod", "shops", &browse_request())
            .await
            .expect("page");
        assert_eq!(page.columns.len(), 1);
        assert_eq!(page.columns[0].name, "id");
        assert_eq!(page.rows[0], vec![TableCellValue::SignedInteger(1)]);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn count_and_estimate_rows_return_an_exact_count() {
        let (root, explorer, _) = scripted_explorer(
            "count",
            &[response(
                "COUNT(*)",
                rows_payload(&[serde_json::json!({"row_count": 42})]),
            )],
        );

        let columns = [text_column("name")];
        let count = explorer
            .count_rows("shop1-prod", "shops", &columns, &browse_request())
            .await
            .expect("count");
        assert_eq!(
            count,
            TableRowCount {
                value: 42,
                is_exact: true
            }
        );
        let estimate = explorer
            .estimate_rows("shop1-prod", "shops", &columns, &browse_request())
            .await
            .expect("estimate");
        assert_eq!(estimate, count);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn count_rows_rejects_a_missing_or_malformed_count() {
        let (root, explorer, _) = scripted_explorer(
            "count-bad",
            &[response(
                "COUNT(*)",
                rows_payload(&[serde_json::json!({"other": 42})]),
            )],
        );
        assert!(matches!(
            explorer
                .count_rows(
                    "shop1-prod",
                    "shops",
                    &[text_column("name")],
                    &browse_request()
                )
                .await
                .expect_err("malformed count"),
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn read_cell_returns_text_null_or_a_stable_error() {
        let (root, explorer, _) = scripted_explorer(
            "read-cell",
            &[response(
                "AS cell",
                rows_payload(&[serde_json::json!({"cell":"hello"})]),
            )],
        );
        let columns = [text_column("id"), text_column("name")];
        let key = single_row_key("id", "7");
        let request = CellReadRequest {
            target_column: "name".to_owned(),
            primary_key_values: key.clone(),
        };
        assert_eq!(
            explorer
                .read_cell_with_columns(
                    "shop1-prod",
                    "shops",
                    &columns,
                    &["id".to_owned()],
                    &request
                )
                .await
                .expect("text cell"),
            Some("hello".to_owned())
        );

        assert!(matches!(
            explorer
                .read_cell_with_columns(
                    "shop1-prod",
                    "shops",
                    &columns,
                    &["id".to_owned()],
                    &CellReadRequest {
                        target_column: "missing".to_owned(),
                        primary_key_values: key.clone(),
                    }
                )
                .await
                .expect_err("unknown column"),
            ConnectorError::InvalidBrowseRequest
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn read_cell_reports_a_stable_error_when_no_row_is_returned() {
        let (root, explorer, _) =
            scripted_explorer("read-cell-empty", &[response("AS cell", rows_payload(&[]))]);
        let columns = [text_column("id"), text_column("name")];
        let error = explorer
            .read_cell_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &["id".to_owned()],
                &CellReadRequest {
                    target_column: "name".to_owned(),
                    primary_key_values: single_row_key("id", "999"),
                },
            )
            .await
            .expect_err("missing row");
        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 read cell"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn create_table_sql_returns_definition_and_enforces_the_bound() {
        let definition = "CREATE TABLE shops (id INTEGER PRIMARY KEY)".to_owned();
        let (root, explorer, _) = scripted_explorer(
            "create-sql",
            &[response(
                "WHERE type IN",
                rows_payload(&[serde_json::json!({"sql": definition.clone()})]),
            )],
        );
        assert_eq!(
            explorer
                .create_table_sql("shop1-prod", "shops")
                .await
                .expect("definition"),
            definition
        );
        fs::remove_dir_all(&root).expect("remove scratch dir");

        let oversized = "x".repeat(MAX_CREATE_TABLE_SQL_BYTES as usize + 1);
        let (root, explorer, _) = scripted_explorer(
            "create-sql-large",
            &[response(
                "WHERE type IN",
                rows_payload(&[serde_json::json!({"sql": oversized})]),
            )],
        );
        assert!(matches!(
            explorer
                .create_table_sql("shop1-prod", "shops")
                .await
                .expect_err("oversized definition"),
            ConnectorError::BoundExceeded {
                kind: "create table sql",
                ..
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn execute_query_returns_bounded_rows_and_derived_columns() {
        let (root, explorer, _) = scripted_explorer(
            "execute-query",
            &[response(
                "FROM widgets",
                rows_payload(&[
                    serde_json::json!({"a":1,"b":"one"}),
                    serde_json::json!({"a":2,"b":"two"}),
                ]),
            )],
        );
        let page = explorer
            .execute_query(
                "shop1-prod",
                &QueryRequest {
                    sql: "SELECT a, b FROM widgets".to_owned(),
                    row_limit: 1,
                },
            )
            .await
            .expect("query page");
        assert_eq!(page.columns.len(), 2);
        assert_eq!(page.rows.len(), 1);
        assert!(page.has_more);
        assert_eq!(
            page.rows[0][1],
            TableCellValue::Text {
                value: "one".to_owned(),
                truncated: false,
            }
        );
        assert_eq!(page.page_size, 1);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn unexpected_write_output_counts_are_rejected() {
        let (root, explorer, _) =
            scripted_explorer("update-shape", &[response("UPDATE ", String::from("[]"))]);
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let error = explorer
            .update_cell_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: single_row_key("id", "7"),
                    new_value: Some("42".to_owned()),
                },
            )
            .await
            .expect_err("no write output");
        assert!(matches!(
            error,
            ConnectorError::DatabaseOperation {
                operation: "d1 parse"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn account_id_is_forwarded_to_the_wrangler_child() {
        let root = scratch_dir("account-id");
        let wrangler = root.join("wrangler");
        write_executable(
            &wrangler,
            "#!/bin/sh\n[ \"$CLOUDFLARE_ACCOUNT_ID\" = \"acct-123\" ] || exit 1\n\
             printf '[{\"success\":true,\"results\":[]}]'\n",
        );
        let explorer = D1Explorer::new(&wrangler, "shop1-prod", Some("acct-123".to_owned()));

        explorer.test_connection().await.expect("account id passed");
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn read_cell_uses_described_schema_and_returns_the_full_value() {
        let (root, explorer, _) = scripted_explorer(
            "read-cell-wrapper",
            &[
                response(
                    "pragma_table_info",
                    rows_payload(&[
                        serde_json::json!({"name":"id","type":"INTEGER","not_null":1,"pk":1}),
                        serde_json::json!({"name":"note","type":"TEXT","not_null":0,"pk":0}),
                    ]),
                ),
                response(
                    "AS cell",
                    rows_payload(&[serde_json::json!({"cell":"full note value"})]),
                ),
            ],
        );

        let value = explorer
            .read_cell(
                "shop1-prod",
                "shops",
                &CellReadRequest {
                    target_column: "note".to_owned(),
                    primary_key_values: single_row_key("id", "7"),
                },
            )
            .await
            .expect("full cell value");
        assert_eq!(value, Some("full note value".to_owned()));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    async fn delete_rows_uses_described_schema_and_reports_the_deleted_count() {
        let (root, explorer, _) = scripted_explorer(
            "delete-wrapper",
            &[
                response(
                    "pragma_table_info",
                    rows_payload(&[
                        serde_json::json!({"name":"id","type":"INTEGER","not_null":1,"pk":1}),
                    ]),
                ),
                response(
                    "DELETE FROM",
                    String::from(r#"[{"results":null,"success":true,"meta":{"changes":1}}]"#),
                ),
            ],
        );

        let deleted = explorer
            .delete_rows(
                "shop1-prod",
                "shops",
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "7")],
                },
            )
            .await
            .expect("delete count");
        assert_eq!(deleted, 1);
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn read_entry_points_reject_bad_databases_tables_and_requests() {
        let explorer = unreachable_explorer();
        let columns = [text_column("name")];
        let request = TableBrowseRequest {
            page_size: 2,
            ..browse_request()
        };
        let query = QueryRequest {
            sql: "SELECT 1".to_owned(),
            row_limit: 2,
        };
        let cell_read = CellReadRequest {
            target_column: "name".to_owned(),
            primary_key_values: single_row_key("id", "7"),
        };

        assert!(explorer
            .describe_primary_key("other-db", "shops")
            .await
            .is_err());
        assert!(explorer.table_overview("other-db", "shops").await.is_err());
        assert!(explorer.table_overview("shop1-prod", "").await.is_err());
        assert!(explorer.list_tables("other-db").await.is_err());
        assert!(explorer.describe_table("other-db", "shops").await.is_err());
        assert!(explorer
            .fetch_page("other-db", "shops", &request)
            .await
            .is_err());
        assert!(explorer
            .fetch_page("shop1-prod", "", &request)
            .await
            .is_err());
        assert!(explorer
            .count_rows("other-db", "shops", &columns, &request)
            .await
            .is_err());
        assert!(explorer
            .count_rows("shop1-prod", "shops", &[], &request)
            .await
            .is_err());
        assert!(explorer
            .count_rows(
                "shop1-prod",
                "shops",
                &columns,
                &TableBrowseRequest {
                    filters: vec![filter("missing", FilterOperator::Equal, Some("x"))],
                    ..browse_request()
                }
            )
            .await
            .is_err());
        assert!(explorer
            .create_table_sql("other-db", "shops")
            .await
            .is_err());
        assert!(explorer.create_table_sql("shop1-prod", "").await.is_err());
        assert!(explorer
            .read_cell("other-db", "shops", &cell_read)
            .await
            .is_err());
        assert!(explorer
            .read_cell_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &["id".to_owned()],
                &cell_read
            )
            .await
            .is_err());
        assert!(explorer
            .read_cell_with_columns("shop1-prod", "", &columns, &["id".to_owned()], &cell_read)
            .await
            .is_err());
        assert!(explorer
            .read_cell_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &["id".to_owned()],
                &CellReadRequest {
                    target_column: "missing".to_owned(),
                    primary_key_values: single_row_key("id", "7"),
                }
            )
            .await
            .is_err());

        assert!(explorer.execute_query("other-db", &query).await.is_err());
        assert!(explorer
            .execute_query(
                "shop1-prod",
                &QueryRequest {
                    sql: "SELECT 1".to_owned(),
                    row_limit: MAX_QUERY_ROWS + 1,
                }
            )
            .await
            .is_err());
        assert!(explorer
            .execute_query(
                "shop1-prod",
                &QueryRequest {
                    sql: "DELETE FROM shops".to_owned(),
                    row_limit: 2,
                }
            )
            .await
            .is_err());
        assert!(explorer
            .execute_query_buffered("other-db", &query, 2)
            .await
            .is_err());
        assert!(explorer
            .execute_query_buffered(
                "shop1-prod",
                &QueryRequest {
                    sql: "SELECT 1".to_owned(),
                    row_limit: MAX_QUERY_ROWS + 1,
                },
                2
            )
            .await
            .is_err());
        assert!(explorer
            .execute_query_buffered(
                "shop1-prod",
                &QueryRequest {
                    sql: "DELETE FROM shops".to_owned(),
                    row_limit: 2,
                },
                2
            )
            .await
            .is_err());
        assert!(explorer
            .fetch_page_with_columns("shop1-prod", "shops", &[], &request)
            .await
            .is_err());
        assert!(explorer
            .fetch_page_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &TableBrowseRequest {
                    page_size: MAX_PAGE_ROWS + 1,
                    ..browse_request()
                }
            )
            .await
            .is_err());
    }

    #[tokio::test]
    async fn write_entry_points_reject_bad_requests_before_a_write() {
        let explorer = unreachable_explorer().with_access_mode(AccessMode::ReadWrite);
        let columns = columns_with_descriptions(&[identity_column("id")]);
        let update = CellUpdateRequest {
            target_column: "id".to_owned(),
            primary_key_values: single_row_key("id", "7"),
            new_value: Some("42".to_owned()),
        };
        let delete = RowDeleteRequest {
            rows: vec![single_row_key("id", "7")],
        };

        assert!(explorer
            .delete_rows("other-db", "shops", &delete)
            .await
            .is_err());
        assert!(explorer
            .delete_rows("shop1-prod", "", &delete)
            .await
            .is_err());
        assert!(explorer
            .delete_rows_with_columns("other-db", "shops", &columns, &["id".to_owned()], &delete)
            .await
            .is_err());
        assert!(explorer
            .delete_rows_with_columns("shop1-prod", "", &columns, &["id".to_owned()], &delete)
            .await
            .is_err());
        assert!(explorer
            .delete_rows_with_columns("shop1-prod", "shops", &[], &["id".to_owned()], &delete)
            .await
            .is_err());
        assert!(explorer
            .delete_rows_with_columns(
                "shop1-prod",
                "shops",
                &columns,
                &["id".to_owned()],
                &RowDeleteRequest { rows: Vec::new() }
            )
            .await
            .is_err());

        assert!(matches!(
            preview_cell_update_sql("", &columns, &["id".to_owned()], &update)
                .expect_err("bad table"),
            ConnectorError::InvalidIdentifier { kind: "table" }
        ));
        assert!(matches!(
            preview_cell_update_sql(
                "shops",
                &columns,
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: single_row_key("id", "a\0b"),
                    new_value: Some("42".to_owned()),
                }
            )
            .expect_err("nul key"),
            ConnectorError::InvalidCellUpdate
        ));
        assert!(matches!(
            preview_cell_update_sql(
                "shops",
                &columns,
                &["id".to_owned()],
                &CellUpdateRequest {
                    target_column: "id".to_owned(),
                    primary_key_values: single_row_key("id", "7"),
                    new_value: Some("a\0b".to_owned()),
                }
            )
            .expect_err("nul value"),
            ConnectorError::InvalidCellUpdate
        ));
        assert!(matches!(
            preview_row_delete_sql(
                "shops",
                &columns,
                &["id".to_owned()],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "a\0b")],
                }
            )
            .expect_err("nul key"),
            ConnectorError::InvalidRowDelete
        ));
    }

    #[test]
    fn literal_bearing_filters_reject_nul_values() {
        for operator in [
            FilterOperator::Contains,
            FilterOperator::DoesNotContain,
            FilterOperator::StartsWith,
            FilterOperator::DoesNotStartWith,
            FilterOperator::EndsWith,
            FilterOperator::DoesNotEndWith,
            FilterOperator::Equal,
            FilterOperator::NotEqual,
            FilterOperator::GreaterThan,
            FilterOperator::GreaterOrEqual,
            FilterOperator::LessThan,
            FilterOperator::LessOrEqual,
            FilterOperator::Between,
            FilterOperator::NotBetween,
            FilterOperator::In,
            FilterOperator::NotIn,
        ] {
            assert!(
                matches!(
                    filter_predicate(&filter("c", operator, Some("a\0b")), "\"c\"")
                        .expect_err("nul value"),
                    ConnectorError::InvalidBrowseRequest
                ),
                "{operator:?} must reject a NUL value"
            );
        }
    }

    #[test]
    fn malformed_pragma_rows_are_rejected_while_decoding_columns() {
        let cases = [
            r#"{"type":"TEXT","not_null":0,"pk":0}"#,
            r#"{"name":"id","not_null":0,"pk":0}"#,
            r#"{"name":"id","type":"TEXT","pk":0}"#,
            r#"{"name":"id","type":"TEXT","not_null":0}"#,
            r#"{"name":"id","type":"TEXT","not_null":0,"pk":-1}"#,
        ];
        for json in cases {
            let row = serde_json::from_str::<D1Row>(json).expect("row json");
            assert!(
                column_from_row(&row).is_err(),
                "malformed schema row must fail: {json}"
            );
        }
    }

    #[tokio::test]
    async fn create_table_sql_reports_a_missing_definition() {
        let (root, explorer, _) = scripted_explorer(
            "create-sql-missing",
            &[response("WHERE type IN", rows_payload(&[]))],
        );
        assert!(matches!(
            explorer
                .create_table_sql("shop1-prod", "shops")
                .await
                .expect_err("no definition"),
            ConnectorError::DatabaseOperation {
                operation: "d1 create table"
            }
        ));
        fs::remove_dir_all(&root).expect("remove scratch dir");
    }

    #[test]
    fn delete_builders_enforce_column_and_identity_guards() {
        assert!(matches!(
            preview_row_delete_sql(
                "shops",
                &[],
                &["id".to_owned()],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "1")],
                }
            )
            .expect_err("no columns"),
            ConnectorError::TableHasNoColumns
        ));
        assert!(matches!(
            preview_row_delete_sql(
                "shops",
                &columns_with_descriptions(&[identity_column("id")]),
                &[],
                &RowDeleteRequest {
                    rows: vec![single_row_key("id", "1")],
                }
            )
            .expect_err("no primary key"),
            ConnectorError::TableHasNoPrimaryKey
        ));
    }
}
