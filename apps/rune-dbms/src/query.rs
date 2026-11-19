//! Typed SQL console controller. Own this state on the app thread, then run
//! `execute_request`/`complete_sql` on a worker; the controller never blocks.
//! The Rust engine/connector remains the only SQL policy and redaction boundary.

use crate::query_statement::{self, SqlStatement};
use my_dbms_ffi::{
    ExplorerEngine, ExplorerError, ProfileAccessMode, ProfileEngine, QueryInput,
    SqlCompletionRecord, TablePageRecord,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// Swift names the engine on connection failures so a D1 test never reads as a
/// MySQL failure. The connection copy stays verbatim for Swift/Rune parity;
/// the query timeout copy is Rune's more actionable wording.
const D1_CONNECTION_FAILED_MESSAGE: &str =
    "Cloudflare D1 could not connect. Check the D1 database name and that wrangler is installed and logged in.";
/// A timeout while running SQL is a query problem, not a connection problem.
/// Keep this separate from the connection-level copy used by Swift.
const D1_QUERY_TIMED_OUT_MESSAGE: &str =
    "The Cloudflare D1 query timed out. Narrow the query and try again.";

#[path = "query_completion.rs"]
pub mod query_completion;
/// Rune view module. Kept public so a host can mount the console in its own
/// split layout without moving query execution into the window shell.
#[path = "query_view.rs"]
pub mod query_view;

/// Current connector/FFI query bound (`MAX_PAGE_ROWS` in connectors). Keep the
/// request within that contract; the engine validates it independently too.
pub const MAX_QUERY_ROWS: u32 = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatementSelection {
    Current,
    All,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryContext {
    pub profile_id: String,
    pub database: String,
    pub access_mode: ProfileAccessMode,
}

#[derive(Clone, Debug)]
pub struct QueryExecutionToken(Arc<AtomicBool>);

impl QueryExecutionToken {
    fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Debug)]
pub struct QueryExecutionRequest {
    pub generation: u64,
    pub profile_id: String,
    pub database: String,
    pub statements: Vec<String>,
    pub row_limit: u32,
    pub token: QueryExecutionToken,
}

#[derive(Clone, Debug)]
pub struct QueryRunResult {
    /// The existing Swift behavior displays the last statement's bounded page.
    pub page: TablePageRecord,
    pub statements_completed: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueryConsoleState {
    Idle,
    Running {
        generation: u64,
        statement_count: usize,
    },
    Succeeded {
        generation: u64,
        statements_completed: usize,
    },
    Failed {
        generation: u64,
        message: String,
    },
    Cancelled {
        generation: u64,
    },
}

#[derive(Clone, Debug)]
pub enum PrepareQuery {
    NoStatements,
    Dispatch(QueryExecutionRequest),
}

/// Injectable boundary for deterministic tests; production can use `FfiQueryApi`.
/// Methods are synchronous because the generated FFI is synchronous. Call only
/// from a worker thread, never from Rune event/update callbacks.
pub trait QueryApi: Send + Sync {
    fn execute_query(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<TablePageRecord, ExplorerError>;
    fn complete_sql(
        &self,
        profile_id: String,
        database: String,
        sql: String,
        caret_utf8: u64,
        active_table: Option<String>,
    ) -> Result<Vec<SqlCompletionRecord>, ExplorerError>;
}

pub struct FfiQueryApi<'a> {
    engine: &'a ExplorerEngine,
}

impl<'a> FfiQueryApi<'a> {
    pub fn new(engine: &'a ExplorerEngine) -> Self {
        Self { engine }
    }
}

impl QueryApi for FfiQueryApi<'_> {
    fn execute_query(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<TablePageRecord, ExplorerError> {
        self.engine.execute_query(profile_id, database, input)
    }
    fn complete_sql(
        &self,
        profile_id: String,
        database: String,
        sql: String,
        caret_utf8: u64,
        active_table: Option<String>,
    ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
        self.engine.complete_sql(
            profile_id,
            database,
            sql.clone(),
            caret_utf8.min(sql.len() as u64),
            active_table,
        )
    }
}

/// An immutable, bounded completion snapshot. The worker does not inspect UI state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryCompletionRequest {
    pub generation: u64,
    pub profile_id: String,
    pub database: String,
    pub tab_id: String,
    pub sql: String,
    pub caret_utf8: usize,
    pub anchor_utf8: usize,
    pub active_table: Option<String>,
    pub manual: bool,
}

pub const MAX_COMPLETION_SQL_BYTES: usize = 64 * 1024;
pub const MAX_COMPLETIONS: usize = 32;

/// Calls the real QueryApi completion boundary. Like Swift's `completeSQL`,
/// the API takes a UTF-8 byte offset, matching Rune's TextEdit focus.
pub fn complete_request(
    api: &dyn QueryApi,
    request: &QueryCompletionRequest,
) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
    if request.sql.len() > MAX_COMPLETION_SQL_BYTES {
        return Err(ExplorerError::InvalidQuery);
    }
    let caret = request.caret_utf8.min(request.sql.len());
    let caret = (0..=caret)
        .rev()
        .find(|offset| request.sql.is_char_boundary(*offset))
        .unwrap_or(0);
    let mut items = api.complete_sql(
        request.profile_id.clone(),
        request.database.clone(),
        request.sql.clone(),
        caret as u64,
        request.active_table.clone(),
    )?;
    items.truncate(MAX_COMPLETIONS);
    Ok(items)
}

pub struct QueryConsoleController {
    generation: u64,
    active_token: Option<QueryExecutionToken>,
    state: QueryConsoleState,
    active_access_mode: Option<ProfileAccessMode>,
    active_engine: ProfileEngine,
}

impl Default for QueryConsoleController {
    fn default() -> Self {
        Self::new()
    }
}

impl QueryConsoleController {
    pub fn new() -> Self {
        Self {
            generation: 0,
            active_token: None,
            state: QueryConsoleState::Idle,
            active_access_mode: None,
            active_engine: ProfileEngine::MySql,
        }
    }

    /// Record the engine of the profile backing this console so connection
    /// failures are reported with the engine that actually failed.
    pub fn set_engine(&mut self, engine: ProfileEngine) {
        self.active_engine = engine;
    }

    pub fn state(&self) -> &QueryConsoleState {
        &self.state
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn prepare(
        &mut self,
        context: &QueryContext,
        source: &str,
        caret_utf16: usize,
        selection: StatementSelection,
        row_limit: u32,
    ) -> PrepareQuery {
        let segments = query_statement::statements(source);
        let selected: Vec<SqlStatement> = match selection {
            StatementSelection::All => segments,
            StatementSelection::Current => {
                query_statement::statement_at_utf16(source, &segments, caret_utf16)
                    .into_iter()
                    .collect()
            }
        };
        let statements: Vec<String> = selected.into_iter().map(|segment| segment.text).collect();
        if statements.is_empty() {
            return PrepareQuery::NoStatements;
        }

        self.supersede();
        let generation = self.generation;
        let request = QueryExecutionRequest {
            generation,
            profile_id: context.profile_id.clone(),
            database: context.database.clone(),
            statements: statements.clone(),
            row_limit: row_limit.clamp(1, MAX_QUERY_ROWS),
            token: QueryExecutionToken::new(),
        };
        self.active_token = Some(request.token.clone());
        self.active_access_mode = Some(context.access_mode);

        // Preserve the console's explicit Run action for both access modes.
        // The engine remains responsible for SQL and connection policy.
        self.state = QueryConsoleState::Running {
            generation,
            statement_count: statements.len(),
        };
        PrepareQuery::Dispatch(request)
    }

    pub fn cancel(&mut self) {
        let cancelled_generation = self.generation;
        if let Some(token) = &self.active_token {
            token.cancel();
        }
        self.active_token = None;
        self.generation = self.generation.wrapping_add(1);
        self.state = QueryConsoleState::Cancelled {
            generation: cancelled_generation,
        };
    }

    /// Apply a worker result only if this is still the active, uncancelled run.
    pub fn accept_result(
        &mut self,
        generation: u64,
        result: Result<QueryRunResult, ExplorerError>,
    ) -> bool {
        if generation != self.generation
            || self
                .active_token
                .as_ref()
                .is_none_or(QueryExecutionToken::is_cancelled)
        {
            return false;
        }
        self.active_token = None;
        self.state = match result {
            Ok(value) => QueryConsoleState::Succeeded {
                generation,
                statements_completed: value.statements_completed,
            },
            Err(error) => QueryConsoleState::Failed {
                generation,
                message: query_error_message(error, self.active_access_mode, self.active_engine),
            },
        };
        true
    }

    fn supersede(&mut self) {
        if let Some(token) = &self.active_token {
            token.cancel();
        }
        self.active_token = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// Executes serially and returns only the final bounded page, matching the
/// existing editor workflow. The token prevents starting subsequent segments
/// and lets hosts drop stale results; current FFI calls cannot be interrupted.
pub fn execute_request(
    api: &dyn QueryApi,
    request: &QueryExecutionRequest,
) -> Result<Option<QueryRunResult>, ExplorerError> {
    let mut page = None;
    let mut count = 0;
    for sql in &request.statements {
        if request.token.is_cancelled() {
            return Ok(None);
        }
        let next = api.execute_query(
            request.profile_id.clone(),
            request.database.clone(),
            QueryInput {
                sql: sql.clone(),
                row_limit: request.row_limit,
            },
        )?;
        count += 1;
        page = Some(next);
    }
    if request.token.is_cancelled() {
        return Ok(None);
    }
    let page = page.ok_or(ExplorerError::InvalidQuery)?;
    Ok(Some(QueryRunResult {
        page,
        statements_completed: count,
    }))
}

/// Keep UI errors independent of SQL/server detail. The FFI currently returns
/// stable redacted enum errors; mapping here prevents accidental debug formatting.
/// Connection failures name the active engine, matching Swift's redacted errors.
pub fn safe_error_message(error: ExplorerError, engine: ProfileEngine) -> String {
    match error {
        ExplorerError::Connection if engine == ProfileEngine::D1 => {
            D1_CONNECTION_FAILED_MESSAGE.into()
        }
        ExplorerError::OperationTimedOut if engine == ProfileEngine::D1 => {
            D1_QUERY_TIMED_OUT_MESSAGE.into()
        }
        ExplorerError::InvalidProfile => "Connection profile is invalid.".into(),
        ExplorerError::ProfileNotFound => "Connection profile was not found.".into(),
        ExplorerError::Persistence => "Application state could not be read.".into(),
        ExplorerError::Connection => "Database connection failed.".into(),
        ExplorerError::Explorer => {
            "The query could not be run. Check the SQL and try again.".into()
        }
        ExplorerError::OperationTimedOut => {
            "The query timed out. Narrow the query and try again.".into()
        }
        ExplorerError::Initialization => "Database engine could not initialize.".into(),
        ExplorerError::ReadOnly => "This connection is read-only.".into(),
        ExplorerError::InvalidCellUpdate => "Cell update request is invalid.".into(),
        ExplorerError::InvalidRowDelete => "Row delete request is invalid.".into(),
        ExplorerError::InvalidQuery => {
            "Query is not allowed by the active connection policy.".into()
        }
        ExplorerError::QueryDecode => "Query result could not be decoded.".into(),
        ExplorerError::RowCountMismatch => "A write did not affect exactly one row.".into(),
        ExplorerError::InvalidConnectionTimeout => "Connection timeout setting is invalid.".into(),
    }
}

fn query_error_message(
    error: ExplorerError,
    access_mode: Option<ProfileAccessMode>,
    engine: ProfileEngine,
) -> String {
    match error {
        ExplorerError::InvalidQuery => match access_mode {
            Some(ProfileAccessMode::ReadOnly) => "This connection is read-only. Only one read statement (SELECT, WITH, SHOW, DESCRIBE, or EXPLAIN — including EXPLAIN ANALYZE) can run here.".into(),
            _ => "Only one statement can run at a time, and USE is not allowed here — the database comes from the active tab.".into(),
        },
        other => safe_error_message(other, engine),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeApi {
        calls: Mutex<Vec<String>>,
    }
    impl QueryApi for FakeApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            input: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            self.calls.lock().unwrap().push(input.sql);
            Ok(TablePageRecord {
                columns: None,
                column_chunks: vec![],
                offset: 0,
                page_size: input.row_limit,
                has_more: false,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: true,
                row_count: 0,
                column_count: 0,
                schema_generation: 0,
                effective_sort: None,
            })
        }
        fn complete_sql(
            &self,
            _: String,
            _: String,
            _: String,
            _: u64,
            _: Option<String>,
        ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
            Ok(vec![])
        }
    }
    fn context(mode: ProfileAccessMode) -> QueryContext {
        QueryContext {
            profile_id: "local-test".into(),
            database: "fixture".into(),
            access_mode: mode,
        }
    }

    #[test]
    fn read_only_dispatches_statement_and_run_file_returns_last_bounded_page() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1; SELECT 2",
            0,
            StatementSelection::All,
            u32::MAX,
        ) {
            PrepareQuery::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(request.row_limit, MAX_QUERY_ROWS);
        let fake = FakeApi {
            calls: Mutex::new(vec![]),
        };
        let result = execute_request(&fake, &request).unwrap().unwrap();
        assert_eq!(result.statements_completed, 2);
        assert_eq!(*fake.calls.lock().unwrap(), ["SELECT 1", "SELECT 2"]);
        assert!(controller.accept_result(request.generation, Ok(result)));
    }

    #[test]
    fn read_write_run_dispatches_directly_and_keeps_engine_policy_boundary() {
        let mut controller = QueryConsoleController::new();
        for sql in ["SELECT 1", "DELETE FROM t"] {
            let request = match controller.prepare(
                &context(ProfileAccessMode::ReadWrite),
                sql,
                0,
                StatementSelection::Current,
                10,
            ) {
                PrepareQuery::Dispatch(request) => request,
                other => panic!("unexpected: {other:?}"),
            };
            assert_eq!(request.statements, [sql]);
            assert!(controller.accept_result(request.generation, Err(ExplorerError::InvalidQuery)));
            assert!(matches!(
                controller.state(),
                QueryConsoleState::Failed { .. }
            ));
        }
    }

    #[test]
    fn superseded_and_cancelled_results_are_dropped_and_errors_are_redacted() {
        let mut controller = QueryConsoleController::new();
        let old = match controller.prepare(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1",
            0,
            StatementSelection::All,
            10,
        ) {
            PrepareQuery::Dispatch(r) => r,
            _ => unreachable!(),
        };
        let new = match controller.prepare(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 2",
            0,
            StatementSelection::All,
            10,
        ) {
            PrepareQuery::Dispatch(r) => r,
            _ => unreachable!(),
        };
        assert!(!controller.accept_result(old.generation, Err(ExplorerError::Explorer)));
        controller.cancel();
        assert!(new.token.is_cancelled());
        assert!(!controller.accept_result(new.generation, Err(ExplorerError::Explorer)));
        assert_eq!(
            safe_error_message(ExplorerError::InvalidQuery, ProfileEngine::MySql),
            "Query is not allowed by the active connection policy."
        );
    }

    #[test]
    fn d1_connection_failure_names_cloudflare_d1_and_wrangler() {
        let message = safe_error_message(ExplorerError::Connection, ProfileEngine::D1);
        assert!(message.contains("Cloudflare D1"), "{message}");
        assert!(message.contains("wrangler"), "{message}");
        assert!(!message.contains("MySQL"), "{message}");
    }

    #[test]
    fn d1_query_timeout_is_distinct_from_connection_failure() {
        let timeout = safe_error_message(ExplorerError::OperationTimedOut, ProfileEngine::D1);
        assert_eq!(timeout, D1_QUERY_TIMED_OUT_MESSAGE);
        assert!(timeout.contains("query timed out"), "{timeout}");
        assert!(!timeout.contains("connection"), "{timeout}");
        assert_ne!(
            timeout,
            safe_error_message(ExplorerError::Connection, ProfileEngine::D1)
        );
        assert_eq!(
            safe_error_message(ExplorerError::InvalidQuery, ProfileEngine::D1),
            "Query is not allowed by the active connection policy."
        );
    }

    #[test]
    fn mysql_connection_keeps_existing_copy_and_query_errors_are_actionable() {
        assert_eq!(
            safe_error_message(ExplorerError::Connection, ProfileEngine::MySql),
            "Database connection failed."
        );
        assert_eq!(
            safe_error_message(ExplorerError::OperationTimedOut, ProfileEngine::MySql),
            "The query timed out. Narrow the query and try again."
        );
        assert_eq!(
            safe_error_message(ExplorerError::Explorer, ProfileEngine::MySql),
            "The query could not be run. Check the SQL and try again."
        );
    }

    #[test]
    fn controller_uses_d1_message_when_active_profile_is_d1() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare(
            &context(ProfileAccessMode::ReadWrite),
            "SELECT 1",
            0,
            StatementSelection::Current,
            10,
        ) {
            PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        controller.set_engine(ProfileEngine::D1);
        assert!(controller.accept_result(request.generation, Err(ExplorerError::Connection)));
        match controller.state() {
            QueryConsoleState::Failed { message, .. } => {
                assert_eq!(message, D1_CONNECTION_FAILED_MESSAGE)
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
