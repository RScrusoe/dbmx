//! Typed SQL console controller. Own this state on the app thread, then run
//! `execute_request`/`complete_sql` on a worker; the controller never blocks.
//! The Rust engine/connector remains the only SQL policy and redaction boundary.

use crate::query_statement::{self, SqlStatement};
use my_dbms_ffi::{
    ContinuationFetchOutcome, ExplainPlan, ExplorerEngine, ExplorerError, ProfileAccessMode,
    ProfileEngine, QueryContinuationGuard, QueryContinuationStart, QueryContinuationStartOutcome,
    QueryInput, SqlCompletionRecord, TablePageRecord,
};
use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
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

/// Collapsible EXPLAIN plan view. Owns no engine or I/O; it renders the bounded
/// plan snapshot held by [`QueryConsoleController`] and toggles UI-only expand
/// state. Process-lifetime only, never durable.
#[path = "explain_view.rs"]
pub mod explain_view;

/// Current connector/FFI query bound (`MAX_PAGE_ROWS` in connectors). Keep the
/// request within that contract; the engine validates it independently too.
pub const MAX_QUERY_ROWS: u32 = 500;

/// A statement status page is a single `result` column. Swift labels these in
/// the results toolbar so a non-SELECT acknowledgement is not read as data.
pub fn is_statement_status_page(page: &TablePageRecord) -> bool {
    page.column_count == 1
        && page
            .columns
            .as_ref()
            .and_then(|columns| columns.first())
            .is_some_and(|column| column.name == "result")
}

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

/// Why a continuation page could not be produced. Distinct copy is required
/// because an expired buffer, an unknown token and a sacrificed live tab are
/// different user situations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContinuationFailure {
    Expired,
    Unknown,
    RerunRequired,
}

impl ContinuationFailure {
    pub fn message(self) -> &'static str {
        match self {
            Self::Expired => "Result expired — rerun the query",
            Self::Unknown => "Continuation token is no longer valid — rerun the query",
            Self::RerunRequired => "A live tab's buffer was evicted — rerun to continue",
        }
    }
}

#[derive(Clone, Debug)]
pub struct QueryExecutionToken {
    cancelled: Arc<AtomicBool>,
    continuation_failure: Arc<AtomicU8>,
}

impl QueryExecutionToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            continuation_failure: Arc::new(AtomicU8::new(0)),
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    /// Set by the worker when a continuation page cannot be produced, so the
    /// app thread can show accurate copy without changing the FFI error type.
    pub fn set_continuation_failure(&self, failure: ContinuationFailure) {
        let code = match failure {
            ContinuationFailure::Expired => 1,
            ContinuationFailure::Unknown => 2,
            ContinuationFailure::RerunRequired => 3,
        };
        self.continuation_failure.store(code, Ordering::Release);
    }
    pub fn continuation_failure(&self) -> Option<ContinuationFailure> {
        match self.continuation_failure.load(Ordering::Acquire) {
            1 => Some(ContinuationFailure::Expired),
            2 => Some(ContinuationFailure::Unknown),
            3 => Some(ContinuationFailure::RerunRequired),
            _ => None,
        }
    }
}

/// One "Load more" request. It carries the generation of the run that produced
/// the continuation so a rerun can fence off stale page requests.
#[derive(Clone, Debug)]
pub struct QueryContinuationFetch {
    pub continuation_id: u64,
    pub loaded_rows: u64,
    pub statements_completed: usize,
}

#[derive(Clone, Debug)]
pub struct QueryExecutionRequest {
    pub generation: u64,
    pub profile_id: String,
    pub database: String,
    pub statements: Vec<String>,
    pub row_limit: u32,
    pub token: QueryExecutionToken,
    /// `Some` for a continuation page request; `None` for a fresh statement run.
    pub continuation: Option<QueryContinuationFetch>,
}

#[derive(Clone, Debug)]
pub struct QueryRunResult {
    /// The existing Swift behavior displays the last statement's bounded page.
    /// For a continuation page this is the accumulated snapshot through the new
    /// page boundary, so the host can replace the grid in one bounded install.
    pub page: TablePageRecord,
    pub statements_completed: usize,
    /// Present only on the first page of a buffered result. Dropping the last
    /// clone releases the Rust continuation (rerun, cancel, or teardown).
    pub continuation_guard: Option<QueryContinuationGuard>,
    /// Non-fatal notice from the engine, e.g. a live tab's buffer was evicted.
    pub rerun_notice: Option<String>,
}

/// One "Explain" request. It carries the generation of the plan so a rerun can
/// fence off a stale plan result. `analyze` is a request, not a permission: the
/// engine re-checks the statement policy before MySQL runs anything.
#[derive(Clone, Debug)]
pub struct ExplainExecutionRequest {
    pub generation: u64,
    pub profile_id: String,
    pub database: String,
    pub sql: String,
    pub analyze: bool,
    pub token: QueryExecutionToken,
}

/// Outcome of preparing an Explain action: either nothing to explain, or a
/// request for the host's worker to dispatch.
#[derive(Clone, Debug)]
pub enum PrepareExplain {
    NoStatement,
    Dispatch(ExplainExecutionRequest),
}

/// Returns the single statement an Explain/Analyze action should target, or
/// `None` when the selection is empty or spans more than one statement. The plan
/// view is always for exactly one statement.
pub fn explain_target(
    source: &str,
    caret_utf16: usize,
    selection: StatementSelection,
) -> Option<String> {
    let segments = query_statement::statements(source);
    let selected: Vec<SqlStatement> = match selection {
        StatementSelection::All => segments,
        StatementSelection::Current => {
            query_statement::statement_at_utf16(source, &segments, caret_utf16)
                .into_iter()
                .collect()
        }
    };
    let mut statements = selected.into_iter();
    let first = statements.next()?;
    if statements.next().is_some() {
        return None;
    }
    Some(first.text)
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

    /// Rust-only continuation boundary. The default keeps existing API fakes
    /// (and the unsplit Swift parity path) unchanged: one bounded page, no
    /// continuation handle.
    fn execute_query_continuation(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        let page = self.execute_query(profile_id, database, input)?;
        Ok(QueryContinuationStart { page, guard: None })
    }

    /// Run-token-tracked continuation boundary. The token lets the engine map
    /// the captured MySQL connection id to one specific run, so a later Stop
    /// cannot target a connection another query has since reused. The default
    /// delegates to the untyped boundary so existing fakes stay unchanged.
    fn execute_query_continuation_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        _run_token: u64,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        self.execute_query_continuation(profile_id, database, input)
    }

    /// Typed first-page outcome. Defaults to the legacy start shape so fakes
    /// and tests keep working without implementing the detailed API.
    fn execute_query_continuation_detailed(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        let start = self.execute_query_continuation(profile_id, database, input)?;
        Ok(match start.guard {
            Some(guard) => QueryContinuationStartOutcome::Started {
                page: start.page,
                guard,
            },
            None => QueryContinuationStartOutcome::SinglePage { page: start.page },
        })
    }

    /// Typed, run-token-tracked first page. Defaults to the untyped detailed
    /// boundary so existing fakes stay unchanged.
    fn execute_query_continuation_detailed_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        _run_token: u64,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        self.execute_query_continuation_detailed(profile_id, database, input)
    }

    /// Rust-only continuation page request. Unsupported by default.
    fn fetch_query_more(
        &self,
        _continuation_id: u64,
        _loaded_rows: u64,
    ) -> Result<TablePageRecord, ExplorerError> {
        Err(ExplorerError::InvalidQuery)
    }

    /// Typed continuation page request. Defaults to mapping the legacy result
    /// onto `Page`/`Expired` so existing fakes stay unchanged.
    fn fetch_query_more_detailed(
        &self,
        continuation_id: u64,
        loaded_rows: u64,
    ) -> ContinuationFetchOutcome {
        match self.fetch_query_more(continuation_id, loaded_rows) {
            Ok(page) => ContinuationFetchOutcome::Page(page),
            Err(_) => ContinuationFetchOutcome::Expired,
        }
    }

    /// Rust-only EXPLAIN entry point. Defaults to unsupported so existing API
    /// fakes (and the unsplit Swift parity path) keep their behavior; the real
    /// engine implementation is the only place that prefixes and runs SQL.
    fn execute_explain(
        &self,
        _profile_id: String,
        _database: String,
        _sql: String,
        _analyze: bool,
    ) -> Result<ExplainPlan, ExplorerError> {
        Err(ExplorerError::Explorer)
    }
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
    fn execute_query_continuation(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        self.engine
            .execute_query_continuation(profile_id, database, input)
    }
    fn execute_query_continuation_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: u64,
    ) -> Result<QueryContinuationStart, ExplorerError> {
        self.engine
            .execute_query_continuation_with_run_token(profile_id, database, input, run_token)
    }
    fn execute_query_continuation_detailed(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        self.engine
            .execute_query_continuation_detailed(profile_id, database, input)
    }
    fn execute_query_continuation_detailed_with_run_token(
        &self,
        profile_id: String,
        database: String,
        input: QueryInput,
        run_token: u64,
    ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
        self.engine
            .execute_query_continuation_detailed_with_run_token(
                profile_id, database, input, run_token,
            )
    }
    fn fetch_query_more(
        &self,
        continuation_id: u64,
        loaded_rows: u64,
    ) -> Result<TablePageRecord, ExplorerError> {
        self.engine.fetch_query_more(continuation_id, loaded_rows)
    }
    fn fetch_query_more_detailed(
        &self,
        continuation_id: u64,
        loaded_rows: u64,
    ) -> ContinuationFetchOutcome {
        self.engine
            .fetch_query_more_detailed(continuation_id, loaded_rows)
    }
    fn execute_explain(
        &self,
        profile_id: String,
        database: String,
        sql: String,
        analyze: bool,
    ) -> Result<ExplainPlan, ExplorerError> {
        self.engine
            .execute_explain(profile_id, database, sql, analyze)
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

/// Console state that belongs to one query tab. A hidden tab moves this out of
/// the shared controller, so a run or Explain on another tab can never install
/// its plan, continuation buffer or result identity into this one.
#[derive(Debug)]
pub(crate) struct QueryControllerSession {
    state: QueryConsoleState,
    active_access_mode: Option<ProfileAccessMode>,
    active_engine: ProfileEngine,
    last_context: Option<QueryContext>,
    continuation_guard: Option<QueryContinuationGuard>,
    last_loaded_rows: u64,
    last_statements_completed: usize,
    explain_plan: Option<ExplainPlan>,
    explain_generation: u64,
    explain_analyze: bool,
    explain_error: Option<String>,
    explain_visible: bool,
    explain_expanded: HashSet<u64>,
}

pub struct QueryConsoleController {
    generation: u64,
    active_token: Option<QueryExecutionToken>,
    state: QueryConsoleState,
    active_access_mode: Option<ProfileAccessMode>,
    active_engine: ProfileEngine,
    /// Context of the last run, reused verbatim by "Load more" so it never
    /// re-derives or re-validates a different statement.
    last_context: Option<QueryContext>,
    continuation_guard: Option<QueryContinuationGuard>,
    last_loaded_rows: u64,
    last_statements_completed: usize,
    /// Process-lifetime EXPLAIN plan for the most recent Explain action. A rerun,
    /// cancel, or a new Explain clears it; it is never persisted.
    explain_plan: Option<ExplainPlan>,
    explain_generation: u64,
    explain_token: Option<QueryExecutionToken>,
    explain_analyze: bool,
    explain_running: bool,
    explain_error: Option<String>,
    explain_visible: bool,
    /// Node ids expanded in the collapsible tree. UI-only, cleared with the plan.
    explain_expanded: HashSet<u64>,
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
            last_context: None,
            continuation_guard: None,
            last_loaded_rows: 0,
            last_statements_completed: 0,
            explain_plan: None,
            explain_generation: 0,
            explain_token: None,
            explain_analyze: false,
            explain_running: false,
            explain_error: None,
            explain_visible: false,
            explain_expanded: HashSet::new(),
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
    /// Engine of the profile backing the active run. Set on every dispatch so
    /// the console can expose engine-specific actions (server-side MySQL stop)
    /// only while that engine is actually running a query.
    pub fn active_engine(&self) -> ProfileEngine {
        self.active_engine
    }
    /// True while this run still owns a live Rust continuation buffer.
    pub fn has_continuation(&self) -> bool {
        self.continuation_guard.is_some()
    }
    /// Context of the run owning the live continuation. Hosts use it to prove a
    /// restored tab still owns its own buffered rows before offering Load more.
    pub fn continuation_context(&self) -> Option<&QueryContext> {
        self.last_context.as_ref()
    }
    pub fn continuation_id(&self) -> Option<u64> {
        self.continuation_guard
            .as_ref()
            .map(QueryContinuationGuard::id)
    }

    /// Move this tab's plan, continuation and result identity out of the shared
    /// console. Work still in flight is abandoned: its tab/generation fence
    /// drops the completion, so a Running state would never settle. The
    /// generation is deliberately left to the host's context invalidation to
    /// bump, which fences any late completion for the tab being left.
    pub(crate) fn take_session(&mut self) -> QueryControllerSession {
        if let Some(token) = &self.active_token {
            token.cancel();
        }
        if let Some(token) = &self.explain_token {
            token.cancel();
        }
        self.active_token = None;
        let state = match &self.state {
            QueryConsoleState::Running { generation, .. } => QueryConsoleState::Cancelled {
                generation: *generation,
            },
            other => other.clone(),
        };
        let session = QueryControllerSession {
            state,
            active_access_mode: self.active_access_mode,
            active_engine: self.active_engine,
            last_context: self.last_context.take(),
            continuation_guard: self.continuation_guard.take(),
            last_loaded_rows: self.last_loaded_rows,
            last_statements_completed: self.last_statements_completed,
            explain_plan: self.explain_plan.take(),
            explain_generation: self.explain_generation,
            explain_analyze: self.explain_analyze,
            explain_error: self.explain_error.take(),
            explain_visible: self.explain_visible,
            explain_expanded: std::mem::take(&mut self.explain_expanded),
        };
        self.clear_explain();
        self.state = QueryConsoleState::Cancelled {
            generation: self.generation,
        };
        session
    }

    /// Reinstall a tab's session after the host has invalidated the shared
    /// context. The controller generation stays current so a completion from
    /// before the switch cannot pass the generation fence.
    pub(crate) fn restore_session(&mut self, session: QueryControllerSession) {
        self.state = session.state;
        self.active_access_mode = session.active_access_mode;
        self.active_engine = session.active_engine;
        self.last_context = session.last_context;
        self.continuation_guard = session.continuation_guard;
        self.last_loaded_rows = session.last_loaded_rows;
        self.last_statements_completed = session.last_statements_completed;
        self.explain_plan = session.explain_plan;
        self.explain_generation = session.explain_generation;
        self.explain_analyze = session.explain_analyze;
        self.explain_error = session.explain_error;
        self.explain_visible = session.explain_visible;
        self.explain_expanded = session.explain_expanded;
        self.explain_running = false;
        self.active_token = None;
    }

    /// Settle a run the host could not dispatch so Running cannot stay latched.
    /// The token stays armed, as in `settle_unstarted_explain`, so an explicitly
    /// delivered completion can still supply engine-specific error copy.
    pub fn settle_unstarted_query(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.state = match std::mem::replace(&mut self.state, QueryConsoleState::Idle) {
            QueryConsoleState::Running { generation, .. } => QueryConsoleState::Failed {
                generation,
                message,
            },
            other => other,
        };
    }

    // -- Explain plan state (process-lifetime, generation-fenced) ------------

    pub fn explain_plan(&self) -> Option<&ExplainPlan> {
        self.explain_plan.as_ref()
    }
    pub fn explain_analyze(&self) -> bool {
        self.explain_analyze
    }
    pub fn set_explain_analyze(&mut self, analyze: bool) {
        self.explain_analyze = analyze;
    }
    pub fn explain_visible(&self) -> bool {
        self.explain_visible
    }
    pub fn set_explain_visible(&mut self, visible: bool) {
        self.explain_visible = visible;
    }
    pub fn explain_running(&self) -> bool {
        self.explain_running
    }
    /// Settle an Explain that the host could not dispatch, so its running flag
    /// cannot stay latched. The generation and token stay intact so an explicit
    /// completion can still deliver the engine-specific error copy.
    pub fn settle_unstarted_explain(&mut self, message: impl Into<String>) {
        self.explain_running = false;
        self.explain_error = Some(message.into());
    }
    pub fn explain_error(&self) -> Option<&str> {
        self.explain_error.as_deref()
    }
    pub fn explain_expanded(&self, id: u64) -> bool {
        self.explain_expanded.contains(&id)
    }
    pub fn toggle_explain_node(&mut self, id: u64) {
        if !self.explain_expanded.remove(&id) {
            self.explain_expanded.insert(id);
        }
    }

    /// Prepare an Explain action for the single statement under the cursor. Any
    /// rerun supersedes the current generation, which fences an older plan.
    pub fn prepare_explain(
        &mut self,
        context: &QueryContext,
        sql: String,
        analyze: bool,
    ) -> PrepareExplain {
        self.supersede();
        self.clear_explain();
        let generation = self.generation;
        self.explain_generation = generation;
        self.explain_analyze = analyze;
        self.explain_visible = true;
        self.explain_running = true;
        let token = QueryExecutionToken::new();
        self.explain_token = Some(token.clone());
        self.active_access_mode = Some(context.access_mode);
        PrepareExplain::Dispatch(ExplainExecutionRequest {
            generation,
            profile_id: context.profile_id.clone(),
            database: context.database.clone(),
            sql,
            analyze,
            token,
        })
    }

    /// Accept a plan only while its generation is current and its token is not
    /// cancelled. A rerun or a new Explain bumps the generation and fences it.
    pub fn accept_explain_result(
        &mut self,
        generation: u64,
        result: Result<ExplainPlan, ExplorerError>,
    ) -> bool {
        if generation != self.generation
            || generation != self.explain_generation
            || self
                .explain_token
                .as_ref()
                .is_none_or(QueryExecutionToken::is_cancelled)
        {
            return false;
        }
        self.explain_token = None;
        self.explain_running = false;
        match result {
            Ok(plan) => {
                self.explain_error = None;
                self.explain_plan = Some(plan.clone());
                self.explain_expanded.clear();
                if let Some(root) = &plan.root {
                    self.explain_expanded.insert(root.id);
                }
            }
            Err(error) => {
                self.explain_plan = None;
                self.explain_error = Some(query_error_message(
                    error,
                    self.active_access_mode,
                    self.active_engine,
                ));
            }
        }
        true
    }

    fn clear_explain(&mut self) {
        self.explain_plan = None;
        self.explain_generation = 0;
        self.explain_token = None;
        self.explain_running = false;
        self.explain_error = None;
        self.explain_visible = false;
        self.explain_expanded.clear();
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
            continuation: None,
        };
        self.active_token = Some(request.token.clone());
        self.active_access_mode = Some(context.access_mode);
        self.last_context = Some(context.clone());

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
        if let Some(token) = &self.explain_token {
            token.cancel();
        }
        self.active_token = None;
        self.generation = self.generation.wrapping_add(1);
        self.continuation_guard = None;
        self.clear_explain();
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
            Ok(value) => {
                if let Some(guard) = value.continuation_guard {
                    self.continuation_guard = Some(guard);
                }
                self.last_loaded_rows = u64::from(value.page.row_count);
                self.last_statements_completed = value.statements_completed;
                QueryConsoleState::Succeeded {
                    generation,
                    statements_completed: value.statements_completed,
                }
            }
            Err(error) => QueryConsoleState::Failed {
                generation,
                message: query_error_message(error, self.active_access_mode, self.active_engine),
            },
        };
        true
    }

    /// Drop the one-shot result gate after a continuation page failed. The run
    /// already succeeded: keep that terminal state and its buffered page, and
    /// clear only the stale token so it no longer reads as in-flight and a late
    /// duplicate page result is fenced off.
    pub fn abandon_failed_continuation(&mut self) {
        self.active_token = None;
    }

    /// Build the next continuation page request for the current run. Returns
    /// `None` when there is no live continuation or the run is not successful.
    pub fn prepare_load_more(&mut self) -> Option<QueryExecutionRequest> {
        let guard = self.continuation_guard.as_ref()?;
        let context = self.last_context.as_ref()?;
        if !matches!(self.state, QueryConsoleState::Succeeded { .. }) {
            return None;
        }
        let request = QueryExecutionRequest {
            generation: self.generation,
            profile_id: context.profile_id.clone(),
            database: context.database.clone(),
            statements: Vec::new(),
            row_limit: 0,
            token: QueryExecutionToken::new(),
            continuation: Some(QueryContinuationFetch {
                continuation_id: guard.id(),
                loaded_rows: self.last_loaded_rows,
                statements_completed: self.last_statements_completed,
            }),
        };
        // Arm the one-shot result gate so this page can be accepted, and so a
        // rerun's `supersede` fences it off by cancelling the same token.
        self.active_token = Some(request.token.clone());
        Some(request)
    }

    fn supersede(&mut self) {
        if let Some(token) = &self.active_token {
            token.cancel();
        }
        if let Some(token) = &self.explain_token {
            token.cancel();
        }
        self.active_token = None;
        self.generation = self.generation.wrapping_add(1);
        self.continuation_guard = None;
        // A rerun invalidates any earlier plan; a new Explain rebuilds it.
        self.clear_explain();
    }
}

/// Executes serially and returns only the final bounded page, matching the
/// existing editor workflow. The token prevents starting subsequent segments
/// and lets hosts drop stale results; current FFI calls cannot be interrupted.
/// A continuation request skips execution entirely and reads the next page from
/// the buffered Rust snapshot.
pub fn execute_request(
    api: &dyn QueryApi,
    request: &QueryExecutionRequest,
) -> Result<Option<QueryRunResult>, ExplorerError> {
    if let Some(fetch) = &request.continuation {
        if request.token.is_cancelled() {
            return Ok(None);
        }
        let outcome = api.fetch_query_more_detailed(fetch.continuation_id, fetch.loaded_rows);
        let page = match outcome {
            ContinuationFetchOutcome::Page(page) => page,
            other => {
                let failure = match other {
                    ContinuationFetchOutcome::Expired => ContinuationFailure::Expired,
                    ContinuationFetchOutcome::Unknown => ContinuationFailure::Unknown,
                    ContinuationFetchOutcome::RerunRequired => ContinuationFailure::RerunRequired,
                    ContinuationFetchOutcome::Page(_) => unreachable!(),
                };
                request.token.set_continuation_failure(failure);
                return Err(ExplorerError::InvalidQuery);
            }
        };
        return Ok(Some(QueryRunResult {
            page,
            statements_completed: fetch.statements_completed,
            continuation_guard: None,
            rerun_notice: None,
        }));
    }

    let mut page = None;
    let mut count = 0;
    let mut continuation_guard = None;
    let mut rerun_notice = None;
    for sql in &request.statements {
        if request.token.is_cancelled() {
            return Ok(None);
        }
        let outcome = api.execute_query_continuation_detailed_with_run_token(
            request.profile_id.clone(),
            request.database.clone(),
            QueryInput {
                sql: sql.clone(),
                row_limit: request.row_limit,
            },
            request.generation,
        )?;
        let (started_page, guard) = match outcome {
            QueryContinuationStartOutcome::Started { page, guard } => (page, Some(guard)),
            QueryContinuationStartOutcome::EvictedLiveTab {
                page,
                guard,
                evicted_id,
            } => {
                rerun_notice = Some(format!(
                    "A live tab's buffer was evicted (id {evicted_id}) — rerun to continue"
                ));
                (page, Some(guard))
            }
            QueryContinuationStartOutcome::SinglePage { page } => (page, None),
        };
        continuation_guard = guard;
        count += 1;
        page = Some(started_page);
    }
    if request.token.is_cancelled() {
        return Ok(None);
    }
    let page = page.ok_or(ExplorerError::InvalidQuery)?;
    Ok(Some(QueryRunResult {
        page,
        statements_completed: count,
        continuation_guard,
        rerun_notice,
    }))
}

/// Executes one Explain request on a worker. The result is a bounded typed plan
/// (or `None` when cancelled); no grid page is produced or installed here.
pub fn execute_explain_request(
    api: &dyn QueryApi,
    request: &ExplainExecutionRequest,
) -> Result<Option<ExplainPlan>, ExplorerError> {
    if request.token.is_cancelled() {
        return Ok(None);
    }
    let plan = api.execute_explain(
        request.profile_id.clone(),
        request.database.clone(),
        request.sql.clone(),
        request.analyze,
    )?;
    if request.token.is_cancelled() {
        return Ok(None);
    }
    Ok(Some(plan))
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
    use my_dbms_ffi::TableColumnRecord;
    use std::sync::Mutex;

    #[test]
    fn statement_status_page_requires_a_single_result_column() {
        let column = |name: &str| TableColumnRecord {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        };
        let mut page = bounded_page(1, false);
        page.column_count = 1;
        page.columns = Some(vec![column("result")]);
        assert!(is_statement_status_page(&page));

        page.columns = Some(vec![column("id")]);
        assert!(!is_statement_status_page(&page));
        page.columns = Some(vec![column("result"), column("id")]);
        page.column_count = 2;
        assert!(!is_statement_status_page(&page));
        page.columns = None;
        assert!(!is_statement_status_page(&page));
    }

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

    fn bounded_page(row_count: u32, has_more: bool) -> TablePageRecord {
        TablePageRecord {
            columns: None,
            column_chunks: vec![],
            offset: 0,
            page_size: 25,
            has_more,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count,
            column_count: 0,
            schema_generation: 0,
            effective_sort: None,
        }
    }

    /// Continuation fake that never executes twice: it tracks requests and
    /// serves larger accumulated snapshots from its own counters.
    struct ContinuingApi {
        store: Arc<my_dbms_ffi::QueryContinuationStore>,
        executions: Mutex<Vec<String>>,
        more: Mutex<Vec<(u64, u64)>>,
    }

    impl ContinuingApi {
        fn new() -> Self {
            Self {
                store: Arc::new(my_dbms_ffi::QueryContinuationStore::new()),
                executions: Mutex::new(vec![]),
                more: Mutex::new(vec![]),
            }
        }
    }

    impl QueryApi for ContinuingApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            _: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            panic!("continuation path must not call plain execute_query")
        }
        fn execute_query_continuation(
            &self,
            _: String,
            _: String,
            input: QueryInput,
        ) -> Result<QueryContinuationStart, ExplorerError> {
            self.executions.lock().unwrap().push(input.sql.clone());
            Ok(QueryContinuationStart {
                page: bounded_page(input.row_limit, true),
                guard: Some(self.store.guard(7)),
            })
        }
        fn fetch_query_more(
            &self,
            continuation_id: u64,
            loaded_rows: u64,
        ) -> Result<TablePageRecord, ExplorerError> {
            self.more
                .lock()
                .unwrap()
                .push((continuation_id, loaded_rows));
            Ok(bounded_page((loaded_rows + 25) as u32, true))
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
    fn continuation_fetch_outcomes_carry_distinct_failure_reasons() {
        for (outcome, expected) in [
            (
                ContinuationFetchOutcome::Expired,
                ContinuationFailure::Expired,
            ),
            (
                ContinuationFetchOutcome::Unknown,
                ContinuationFailure::Unknown,
            ),
            (
                ContinuationFetchOutcome::RerunRequired,
                ContinuationFailure::RerunRequired,
            ),
        ] {
            struct Fake {
                outcome: std::sync::Mutex<Option<ContinuationFetchOutcome>>,
            }
            impl QueryApi for Fake {
                fn execute_query(
                    &self,
                    _: String,
                    _: String,
                    _: QueryInput,
                ) -> Result<TablePageRecord, ExplorerError> {
                    unreachable!()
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
                fn fetch_query_more_detailed(&self, _: u64, _: u64) -> ContinuationFetchOutcome {
                    self.outcome.lock().unwrap().take().unwrap()
                }
            }
            let request = QueryExecutionRequest {
                generation: 1,
                profile_id: "p".into(),
                database: "d".into(),
                statements: Vec::new(),
                row_limit: 0,
                token: QueryExecutionToken::new(),
                continuation: Some(QueryContinuationFetch {
                    continuation_id: 7,
                    loaded_rows: 25,
                    statements_completed: 1,
                }),
            };
            let api = Fake {
                outcome: std::sync::Mutex::new(Some(outcome)),
            };
            assert!(execute_request(&api, &request).is_err());
            assert_eq!(request.token.continuation_failure(), Some(expected));
            assert!(!expected.message().is_empty());
            assert_ne!(
                ContinuationFailure::Expired.message(),
                ContinuationFailure::Unknown.message()
            );
        }
    }

    #[test]
    fn detailed_start_surfaces_an_evicted_live_tab_as_a_rerun_notice() {
        struct Fake {
            outcome: std::sync::Mutex<Option<QueryContinuationStartOutcome>>,
        }
        impl QueryApi for Fake {
            fn execute_query(
                &self,
                _: String,
                _: String,
                _: QueryInput,
            ) -> Result<TablePageRecord, ExplorerError> {
                unreachable!()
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
            fn execute_query_continuation_detailed_with_run_token(
                &self,
                _: String,
                _: String,
                _: QueryInput,
                _: u64,
            ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
                Ok(self.outcome.lock().unwrap().take().unwrap())
            }
        }
        let store = Arc::new(my_dbms_ffi::QueryContinuationStore::new());
        let api = Fake {
            outcome: std::sync::Mutex::new(Some(QueryContinuationStartOutcome::EvictedLiveTab {
                page: bounded_page(25, true),
                guard: store.guard(11),
                evicted_id: 9,
            })),
        };
        let request = QueryExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            statements: vec!["SELECT 1".into()],
            row_limit: 25,
            token: QueryExecutionToken::new(),
            continuation: None,
        };
        let result = execute_request(&api, &request).unwrap().unwrap();
        assert!(result
            .rerun_notice
            .as_deref()
            .is_some_and(|notice| notice.contains('9')));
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

    fn first_continuation_run(
        controller: &mut QueryConsoleController,
        api: &ContinuingApi,
    ) -> QueryExecutionRequest {
        let request = match controller.prepare(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1",
            0,
            StatementSelection::Current,
            25,
        ) {
            PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let result = execute_request(api, &request).unwrap().unwrap();
        assert!(controller.accept_result(request.generation, Ok(result)));
        request
    }

    #[test]
    fn load_more_reads_the_buffered_snapshot_without_reexecuting() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        let first = first_continuation_run(&mut controller, &api);
        assert!(controller.has_continuation());
        assert_eq!(*api.executions.lock().unwrap(), ["SELECT 1"]);

        let more_request = controller
            .prepare_load_more()
            .expect("a successful buffered run has a continuation");
        assert_eq!(more_request.generation, first.generation);
        let fetch = more_request.continuation.as_ref().unwrap();
        assert_eq!(fetch.continuation_id, 7);
        assert_eq!(fetch.loaded_rows, 25);
        assert_eq!(fetch.statements_completed, 1);
        assert!(more_request.statements.is_empty());

        let more = execute_request(&api, &more_request).unwrap().unwrap();
        assert_eq!(more.page.row_count, 50);
        assert!(more.continuation_guard.is_none());
        assert_eq!(*api.executions.lock().unwrap(), ["SELECT 1"]);
        assert_eq!(*api.more.lock().unwrap(), [(7, 25)]);

        // A continuation page keeps the original buffer alive.
        assert!(controller.accept_result(more_request.generation, Ok(more)));
        assert!(controller.has_continuation());
    }

    #[test]
    fn failed_continuation_clears_token_without_touching_succeeded_state() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        let first = first_continuation_run(&mut controller, &api);
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Succeeded { .. }
        ));

        let more_request = controller.prepare_load_more().unwrap();
        assert!(controller.active_token.is_some());

        controller.abandon_failed_continuation();
        assert!(controller.active_token.is_none());
        assert!(
            matches!(controller.state(), QueryConsoleState::Succeeded { .. }),
            "the terminal state survives a failed page"
        );
        assert!(controller.has_continuation(), "the buffered page survives");
        assert_eq!(more_request.generation, first.generation);

        // A late/duplicate page result for the abandoned token is ignored.
        assert!(!controller.accept_result(
            more_request.generation,
            Ok(QueryRunResult {
                page: bounded_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            })
        ));
    }

    #[test]
    fn rerun_releases_the_previous_continuation_and_fences_its_page() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        let first = first_continuation_run(&mut controller, &api);
        let stale = controller.prepare_load_more().unwrap();

        let second = match controller.prepare(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 2",
            0,
            StatementSelection::Current,
            25,
        ) {
            PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert_ne!(second.generation, first.generation);
        assert!(!controller.has_continuation(), "rerun released the buffer");
        assert!(controller.prepare_load_more().is_none());

        // The rerun cancelled the stale request's token before any work ran.
        assert!(execute_request(&api, &stale).unwrap().is_none());
        assert!(!controller.accept_result(
            stale.generation,
            Ok(QueryRunResult {
                page: bounded_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            })
        ));
    }

    #[test]
    fn cancel_releases_the_live_continuation() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        first_continuation_run(&mut controller, &api);
        assert!(controller.has_continuation());
        controller.cancel();
        assert!(!controller.has_continuation());
        assert!(controller.prepare_load_more().is_none());
    }

    fn sample_plan(analyze: bool) -> ExplainPlan {
        ExplainPlan {
            root: Some(my_dbms_ffi::ExplainPlanNode {
                id: 1,
                operation: "QUERY BLOCK".into(),
                detail: None,
                estimated_cost: Some(2.4),
                estimated_rows: Some(10.0),
                actual_rows: analyze.then_some(12),
                actual_time_ms: analyze.then_some(1.5),
                children: vec![my_dbms_ffi::ExplainPlanNode {
                    id: 2,
                    operation: "TABLE".into(),
                    detail: Some("customers".into()),
                    ..Default::default()
                }],
            }),
            node_count: 2,
            truncated: false,
            analyze,
        }
    }

    struct ExplainApi {
        calls: Mutex<Vec<(String, bool)>>,
        fail: bool,
    }
    impl QueryApi for ExplainApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            _: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            panic!("explain path must not call execute_query")
        }
        fn execute_explain(
            &self,
            _: String,
            _: String,
            sql: String,
            analyze: bool,
        ) -> Result<ExplainPlan, ExplorerError> {
            self.calls.lock().unwrap().push((sql, analyze));
            if self.fail {
                Err(ExplorerError::InvalidQuery)
            } else {
                Ok(sample_plan(analyze))
            }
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

    #[test]
    fn explain_target_requires_exactly_one_statement() {
        assert_eq!(
            explain_target("SELECT 1; SELECT 2", 0, StatementSelection::All),
            None
        );
        assert_eq!(
            explain_target("SELECT 1", 0, StatementSelection::All).as_deref(),
            Some("SELECT 1")
        );
    }

    #[test]
    fn prepare_explain_dispatches_with_analyze_flag_and_installs_plan() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT * FROM customers".into(),
            true,
        ) {
            PrepareExplain::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(request.analyze);
        let api = ExplainApi {
            calls: Mutex::new(vec![]),
            fail: false,
        };
        let plan = execute_explain_request(&api, &request).unwrap().unwrap();
        assert!(plan.analyze);
        assert!(controller.accept_explain_result(request.generation, Ok(plan)));
        assert_eq!(controller.explain_plan().unwrap().node_count, 2);
        assert!(controller.explain_visible());
        assert!(controller.explain_expanded(1));
        assert_eq!(
            *api.calls.lock().unwrap(),
            vec![("SELECT * FROM customers".into(), true)]
        );
    }

    #[test]
    fn a_rerun_or_new_explain_fences_the_previous_plan() {
        let mut controller = QueryConsoleController::new();
        let first = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadWrite),
            "SELECT 1".into(),
            false,
        ) {
            PrepareExplain::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        let api = ExplainApi {
            calls: Mutex::new(vec![]),
            fail: false,
        };
        let plan = execute_explain_request(&api, &first).unwrap().unwrap();
        assert!(controller.accept_explain_result(first.generation, Ok(plan)));

        // A normal rerun supersedes the generation and clears the plan.
        let request = match controller.prepare(
            &context(ProfileAccessMode::ReadWrite),
            "SELECT 2",
            0,
            StatementSelection::Current,
            25,
        ) {
            PrepareQuery::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(controller.explain_plan().is_none());
        assert!(!controller.explain_visible());
        assert!(!controller.accept_explain_result(first.generation, Ok(sample_plan(false))));
        assert_eq!(request.statements, vec!["SELECT 2".to_string()]);

        // An in-flight Explain is cancelled by a rerun, so its worker result is
        // never produced even if the host raced to call the API.
        let in_flight = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadWrite),
            "SELECT 3".into(),
            false,
        ) {
            PrepareExplain::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        let _rerun = match controller.prepare(
            &context(ProfileAccessMode::ReadWrite),
            "SELECT 4",
            0,
            StatementSelection::Current,
            25,
        ) {
            PrepareQuery::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(execute_explain_request(&api, &in_flight).unwrap().is_none());
    }

    #[test]
    fn stale_explain_result_is_ignored_and_errors_are_redacted() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadWrite),
            "UPDATE t SET x = 1".into(),
            true,
        ) {
            PrepareExplain::Dispatch(r) => r,
            other => panic!("unexpected: {other:?}"),
        };
        let api = ExplainApi {
            calls: Mutex::new(vec![]),
            fail: true,
        };
        assert!(execute_explain_request(&api, &request).is_err());
        assert!(
            controller.accept_explain_result(request.generation, Err(ExplorerError::InvalidQuery))
        );
        assert!(controller.explain_plan().is_none());
        assert!(controller.explain_error().is_some());
        assert!(!controller
            .accept_explain_result(request.generation.wrapping_sub(1), Ok(sample_plan(true))));
    }
}
