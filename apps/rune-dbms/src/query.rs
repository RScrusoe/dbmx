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
/// A tab switch stops waiting for the hidden tab's run. The snapshot must carry
/// a terminal message so returning to the tab never shows a frozen "Running query…".
/// Local cancellation cannot revoke a statement already sent to the server, so
/// the copy must not claim the work stopped.
pub const TAB_SWITCH_CANCELLED_MESSAGE: &str =
    "Stopped waiting after switching tabs — a statement already sent may still be running on the server.";
/// Honest copy attached to a run whose worker saw a cancel after it had already
/// completed one or more statements. The retained rows are partial results.
pub const PARTIAL_RESULT_NOTICE: &str =
    "Partial results only — a statement already sent may still finish in the background.";
/// A successful run that cannot be displayed is not a failed SQL execution.
/// Keep the copy about the result shape, never about the query being invalid.
pub const QUERY_PAGE_SHAPE_MESSAGE: &str =
    "The query ran, but its result could not be displayed. Rerun it, or narrow the selected columns.";
/// Redacted worker-panic copy. No panic payload, SQL, or connection detail is
/// exposed to the UI or logs.
const WORKER_PANIC_MESSAGE: &str = "The operation stopped unexpectedly. Try again.";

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
    worker_panic: Arc<AtomicBool>,
    page_shape_failure: Arc<AtomicBool>,
}

impl QueryExecutionToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            continuation_failure: Arc::new(AtomicU8::new(0)),
            worker_panic: Arc::new(AtomicBool::new(false)),
            page_shape_failure: Arc::new(AtomicBool::new(false)),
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
    /// Set by the guarded worker when a panic was caught before it could reach
    /// the app thread. The controller uses it to settle with honest copy.
    pub fn set_worker_panic(&self) {
        self.worker_panic.store(true, Ordering::Release);
    }
    pub fn worker_panicked(&self) -> bool {
        self.worker_panic.load(Ordering::Acquire)
    }
    /// Mark that the SQL succeeded but its page could not be shaped for the
    /// grid. A host that maps that failure onto `ExplorerError::QueryDecode`
    /// should call this so the controller can report a display problem instead
    /// of blaming the SQL.
    pub fn set_page_shape_failure(&self) {
        self.page_shape_failure.store(true, Ordering::Release);
    }
    pub fn page_shape_failed(&self) -> bool {
        self.page_shape_failure.load(Ordering::Acquire)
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

impl QueryExecutionRequest {
    /// The exact bytes handed to the SQL API, in dispatch order. Statement
    /// splitting trims each segment, so the editor source is not what ran.
    /// Hosts must record this value (never the raw source) as the run's SQL.
    pub fn sent_sql(&self) -> String {
        self.statements.join("\n")
    }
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

/// A detectable run action. The UI needs the guard and fallback branches to be
/// visible: neither may silently start or silently replace a query.
#[derive(Clone, Debug)]
pub enum RunOutcome {
    NoStatements,
    AlreadyRunning {
        generation: u64,
    },
    FellBackToCurrent {
        generation: u64,
        request: QueryExecutionRequest,
    },
    Dispatched(QueryExecutionRequest),
}

impl RunOutcome {
    /// Honest, user-visible notice for the non-dispatch branches.
    pub fn notice(&self) -> Option<&'static str> {
        match self {
            Self::NoStatements => Some("Place the caret in a SQL statement to run it."),
            Self::AlreadyRunning { .. } => {
                Some("A query is already running. Wait for it to finish, or Stop it first.")
            }
            Self::FellBackToCurrent { .. } => Some(
                "The selection spans more than one statement, so the statement at the caret was run instead.",
            ),
            Self::Dispatched(_) => None,
        }
    }

    /// The request to hand to the host's worker, when one was armed.
    pub fn request(self) -> Option<QueryExecutionRequest> {
        match self {
            Self::FellBackToCurrent { request, .. } | Self::Dispatched(request) => Some(request),
            _ => None,
        }
    }

    pub fn generation(&self) -> Option<u64> {
        match self {
            Self::AlreadyRunning { generation } | Self::FellBackToCurrent { generation, .. } => {
                Some(*generation)
            }
            Self::Dispatched(request) => Some(request.generation),
            Self::NoStatements => None,
        }
    }
}

/// Why a run was invalidated by an Explain action, so the host can clear only
/// the result identity that the plan replaced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplainInvalidation {
    /// Exact SQL the Explain targets. Never logged or rendered.
    pub sql: String,
    /// True when a query result (rows or a buffered continuation) was present.
    pub had_result: bool,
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
    last_dispatched_sql: Option<String>,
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
    explain_sql: String,
    explain_context: Option<QueryContext>,
    explain_failed_sql: Option<String>,
    /// Terminal copy for a run that was cancelled by leaving its tab.
    terminal_message: Option<String>,
}

impl QueryControllerSession {
    pub(crate) fn terminal_message(&self) -> Option<&str> {
        self.terminal_message.as_deref()
    }
}

pub struct QueryConsoleController {
    generation: u64,
    active_token: Option<QueryExecutionToken>,
    state: QueryConsoleState,
    active_access_mode: Option<ProfileAccessMode>,
    active_engine: ProfileEngine,
    /// Exact SQL bytes of the last dispatched run. The UI model may clear its
    /// copy on failure, but this controller record is the dispatch truth used
    /// to prove what was actually sent.
    last_dispatched_sql: Option<String>,
    /// Context of the last run, reused verbatim by "Load more" so it never
    /// re-derives or re-validates a different statement.
    last_context: Option<QueryContext>,
    continuation_guard: Option<QueryContinuationGuard>,
    last_loaded_rows: u64,
    last_statements_completed: usize,
    load_more_in_flight: bool,
    /// One-shot: a cancelled run's completed page was retained, so a duplicate
    /// worker completion cannot install it twice.
    partial_result_retained: bool,
    /// One-shot: a page request was cancelled by a supersede or tab switch. The
    /// host mirrors this onto its own Load more flag.
    load_more_settled: bool,
    /// One-shot: Explain replaced a query result, so stale rows/has_more/SQL
    /// must not survive into the plan view.
    explain_invalidation: Option<ExplainInvalidation>,
    /// Exact SQL of the in-flight or last completed Explain. A retry reuses the
    /// statement that actually failed instead of whatever the editor now holds.
    explain_sql: String,
    explain_context: Option<QueryContext>,
    explain_failed_sql: Option<String>,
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
            last_dispatched_sql: None,
            last_context: None,
            continuation_guard: None,
            last_loaded_rows: 0,
            last_statements_completed: 0,
            load_more_in_flight: false,
            partial_result_retained: false,
            load_more_settled: false,
            explain_invalidation: None,
            explain_sql: String::new(),
            explain_context: None,
            explain_failed_sql: None,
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
    /// Exact SQL of the last dispatched run, byte-identical to what the worker
    /// receives. Never derived from the editor buffer after dispatch.
    pub fn last_dispatched_sql(&self) -> Option<&str> {
        self.last_dispatched_sql.as_deref()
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
    /// True while a Load more page request is armed. The host mirrors this onto
    /// its own flag so a supersede cannot strand a disabled button.
    pub fn load_more_in_flight(&self) -> bool {
        self.load_more_in_flight
    }
    /// Consume the one-shot notice that an in-flight page request was settled
    /// by a supersede, cancel, or tab switch.
    pub fn take_load_more_settled(&mut self) -> bool {
        std::mem::take(&mut self.load_more_settled)
    }
    /// Consume the result identity an Explain replaced. The host clears rows,
    /// `has_more` and `last_run_sql` so a plan never sits over stale results.
    pub fn take_explain_invalidation(&mut self) -> Option<ExplainInvalidation> {
        self.explain_invalidation.take()
    }
    /// True only for the current, uncancelled run. Hosts must fence model
    /// mutations on this before applying a failed continuation page.
    pub fn is_current_run(&self, generation: u64) -> bool {
        generation == self.generation
            && self
                .active_token
                .as_ref()
                .is_some_and(|token| !token.is_cancelled())
    }
    /// Fence and settle a failed Load more page. Returns false for a stale
    /// completion, so the caller must not mutate the newer run's model.
    pub fn accept_failed_continuation(&mut self, generation: u64) -> bool {
        if !self.is_current_run(generation) {
            return false;
        }
        self.load_more_in_flight = false;
        self.active_token = None;
        true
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
        if self.load_more_in_flight {
            self.load_more_settled = true;
            self.load_more_in_flight = false;
        }
        self.partial_result_retained = false;
        let was_running = matches!(self.state, QueryConsoleState::Running { .. });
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
            last_dispatched_sql: self.last_dispatched_sql.take(),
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
            explain_sql: std::mem::take(&mut self.explain_sql),
            explain_context: self.explain_context.take(),
            explain_failed_sql: self.explain_failed_sql.take(),
            terminal_message: was_running.then(|| TAB_SWITCH_CANCELLED_MESSAGE.to_owned()),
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
        self.last_dispatched_sql = session.last_dispatched_sql;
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
        self.explain_sql = session.explain_sql;
        self.explain_context = session.explain_context;
        self.explain_failed_sql = session.explain_failed_sql;
        self.explain_running = false;
        self.active_token = None;
        self.load_more_in_flight = false;
        self.partial_result_retained = false;
    }

    /// Settle a run the host could not dispatch so Running cannot stay latched.
    /// The token stays armed, as in `settle_unstarted_explain`, so an explicitly
    /// delivered completion can still supply engine-specific error copy.
    pub fn settle_unstarted_query(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.settle_load_more();
        self.state = match std::mem::replace(&mut self.state, QueryConsoleState::Idle) {
            QueryConsoleState::Running { generation, .. } => QueryConsoleState::Failed {
                generation,
                message,
            },
            other => other,
        };
    }

    /// Last-resort controller-side settle for a worker panic or a lost host
    /// completion. Leaves Running only with a terminal failure state.
    pub fn settle_worker_panic(&mut self) {
        self.settle_load_more();
        self.state = match std::mem::replace(&mut self.state, QueryConsoleState::Idle) {
            QueryConsoleState::Running { generation, .. }
            | QueryConsoleState::Succeeded { generation, .. } => QueryConsoleState::Failed {
                generation,
                message: WORKER_PANIC_MESSAGE.to_owned(),
            },
            other => other,
        };
        self.explain_running = false;
        self.explain_error = Some(WORKER_PANIC_MESSAGE.to_owned());
    }

    fn settle_load_more(&mut self) {
        if self.load_more_in_flight {
            self.load_more_settled = true;
        }
        self.load_more_in_flight = false;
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
        if !self.explain_sql.is_empty() {
            self.explain_failed_sql = Some(self.explain_sql.clone());
        }
    }
    pub fn explain_error(&self) -> Option<&str> {
        self.explain_error.as_deref()
    }
    /// Dismiss the error banner without retrying. The next Explain prepares its
    /// own SQL, so no retry target may survive the dismissal.
    pub fn dismiss_explain_error(&mut self) {
        self.explain_error = None;
        self.explain_failed_sql = None;
    }
    /// SQL of the failed Explain, used by Retry so it explains the statement
    /// that actually failed rather than whatever the editor holds now.
    pub fn explain_failed_sql(&self) -> Option<&str> {
        self.explain_failed_sql.as_deref()
    }
    pub fn explain_sql(&self) -> &str {
        &self.explain_sql
    }
    pub fn explain_context(&self) -> Option<&QueryContext> {
        self.explain_context.as_ref()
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
        self.explain_sql = sql.clone();
        self.explain_context = Some(context.clone());
        self.explain_invalidation = Some(ExplainInvalidation {
            sql: sql.clone(),
            had_result: self.last_loaded_rows > 0 || self.continuation_guard.is_some(),
        });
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
        let worker_panicked = self
            .explain_token
            .as_ref()
            .is_some_and(QueryExecutionToken::worker_panicked);
        self.explain_token = None;
        self.explain_running = false;
        match result {
            Ok(plan) => {
                self.explain_error = None;
                self.explain_failed_sql = None;
                self.explain_plan = Some(plan.clone());
                self.explain_expanded.clear();
                if let Some(root) = &plan.root {
                    self.explain_expanded.insert(root.id);
                }
            }
            Err(error) => {
                self.explain_plan = None;
                self.explain_failed_sql = Some(self.explain_sql.clone());
                self.explain_error = Some(if worker_panicked {
                    WORKER_PANIC_MESSAGE.to_owned()
                } else {
                    explain_error_message(error, self.active_access_mode, self.active_engine)
                });
            }
        }
        true
    }

    fn clear_explain(&mut self) {
        self.explain_plan = None;
        self.explain_context = None;
        self.explain_generation = 0;
        self.explain_token = None;
        self.explain_running = false;
        self.explain_error = None;
        self.explain_visible = false;
        self.explain_expanded.clear();
    }

    /// Explicit action outcome. Use this instead of `prepare` when the host
    /// needs to surface the running guard or a selection fallback honestly.
    pub fn prepare_with_outcome(
        &mut self,
        context: &QueryContext,
        source: &str,
        caret_utf16: usize,
        selection: StatementSelection,
        row_limit: u32,
    ) -> RunOutcome {
        if matches!(self.state, QueryConsoleState::Running { .. }) {
            // B1: a second Cmd+Return must not supersede the first run.
            return RunOutcome::AlreadyRunning {
                generation: self.generation,
            };
        }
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
            return RunOutcome::NoStatements;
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
        self.last_dispatched_sql = Some(request.sent_sql());

        // Preserve the console's explicit Run action for both access modes.
        // The engine remains responsible for SQL and connection policy.
        self.state = QueryConsoleState::Running {
            generation,
            statement_count: statements.len(),
        };
        RunOutcome::Dispatched(request)
    }

    /// Run an editor selection, or report that it spanned statements and the
    /// statement at the caret was run instead. The fallback is detectable so
    /// the host cannot silently mislabel what was sent.
    pub fn prepare_selection_with_outcome(
        &mut self,
        context: &QueryContext,
        source: &str,
        caret_utf16: usize,
        selected_sql: &str,
        row_limit: u32,
    ) -> RunOutcome {
        if query_statement::single_statement(selected_sql).is_some() {
            return self.prepare_with_outcome(
                context,
                selected_sql,
                0,
                StatementSelection::All,
                row_limit,
            );
        }
        match self.prepare_with_outcome(
            context,
            source,
            caret_utf16,
            StatementSelection::Current,
            row_limit,
        ) {
            RunOutcome::Dispatched(request) => RunOutcome::FellBackToCurrent {
                generation: request.generation,
                request,
            },
            other => other,
        }
    }

    /// Legacy compatibility entry point. Hosts that want the running guard and
    /// honest fallback notices must call `prepare_with_outcome` (or
    /// `prepare_selection_with_outcome`); this path preserves the historical
    /// supersede behavior so existing hosts and their tests stay unchanged.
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
            statements,
            row_limit: row_limit.clamp(1, MAX_QUERY_ROWS),
            token: QueryExecutionToken::new(),
            continuation: None,
        };
        self.active_token = Some(request.token.clone());
        self.active_access_mode = Some(context.access_mode);
        self.last_context = Some(context.clone());
        self.last_dispatched_sql = Some(request.sent_sql());
        self.state = QueryConsoleState::Running {
            generation,
            statement_count: request.statements.len(),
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
        self.settle_load_more();
        self.generation = self.generation.wrapping_add(1);
        self.continuation_guard = None;
        self.partial_result_retained = false;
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
        let worker_panicked = self
            .active_token
            .as_ref()
            .is_some_and(QueryExecutionToken::worker_panicked);
        let page_shape_failed = self
            .active_token
            .as_ref()
            .is_some_and(QueryExecutionToken::page_shape_failed);
        self.active_token = None;
        self.settle_load_more();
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
                message: if worker_panicked {
                    WORKER_PANIC_MESSAGE.to_owned()
                } else if page_shape_failed {
                    QUERY_PAGE_SHAPE_MESSAGE.to_owned()
                } else {
                    query_error_message(error, self.active_access_mode, self.active_engine)
                },
            },
        };
        true
    }

    /// Accept the partial page a worker managed to finish before it observed a
    /// Stop or tab switch. Only the run's own cancelled generation qualifies; a
    /// superseded run remains fenced. The rows are retained, but the continuation
    /// is not: a statement already sent may still be running, so paging that
    /// buffer would no longer describe one completed query.
    pub fn accept_partial_result(&mut self, generation: u64, result: &QueryRunResult) -> bool {
        // `cancel()` bumps the controller generation to fence late completions,
        // so the cancelled generation lives in the terminal state, not in
        // `self.generation`. A newer run changes that state and is fenced here.
        if self.partial_result_retained
            || !matches!(
                self.state,
                QueryConsoleState::Cancelled {
                    generation: cancelled,
                } if cancelled == generation
            )
        {
            return false;
        }
        self.partial_result_retained = true;
        self.last_loaded_rows = u64::from(result.page.row_count);
        self.last_statements_completed = result.statements_completed;
        self.continuation_guard = None;
        self.active_token = None;
        true
    }

    /// Drop the one-shot result gate after a continuation page failed. The run
    /// already succeeded: keep that terminal state and its buffered page, and
    /// clear only the stale token so it no longer reads as in-flight and a late
    /// duplicate page result is fenced off.
    pub fn abandon_failed_continuation(&mut self) {
        self.active_token = None;
        self.settle_load_more();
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
        self.load_more_in_flight = true;
        self.load_more_settled = false;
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
        self.settle_load_more();
        self.generation = self.generation.wrapping_add(1);
        self.continuation_guard = None;
        self.partial_result_retained = false;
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
            return partial_run_result(page, count, continuation_guard, rerun_notice);
        }
        let outcome = match api.execute_query_continuation_detailed_with_run_token(
            request.profile_id.clone(),
            request.database.clone(),
            QueryInput {
                sql: sql.clone(),
                row_limit: request.row_limit,
            },
            request.generation,
        ) {
            Ok(outcome) => outcome,
            Err(_error) if request.token.is_cancelled() => {
                return partial_run_result(page, count, continuation_guard, rerun_notice)
            }
            Err(error) => return Err(error),
        };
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
        return partial_run_result(page, count, continuation_guard, rerun_notice);
    }
    let page = page.ok_or(ExplorerError::InvalidQuery)?;
    Ok(Some(QueryRunResult {
        page,
        statements_completed: count,
        continuation_guard,
        rerun_notice,
    }))
}

/// A cancel stops waiting between statements; it cannot revoke a statement the
/// server already accepted. Return the last completed page when one exists so a
/// host can keep the partial progress, with copy that says so. With no completed
/// statement there is nothing honest to display.
fn partial_run_result(
    page: Option<TablePageRecord>,
    statements_completed: usize,
    continuation_guard: Option<QueryContinuationGuard>,
    mut rerun_notice: Option<String>,
) -> Result<Option<QueryRunResult>, ExplorerError> {
    let Some(page) = page.filter(|_| statements_completed > 0) else {
        return Ok(None);
    };
    match &mut rerun_notice {
        Some(notice) => {
            notice.push_str(" · ");
            notice.push_str(PARTIAL_RESULT_NOTICE);
        }
        None => rerun_notice = Some(PARTIAL_RESULT_NOTICE.to_owned()),
    }
    Ok(Some(QueryRunResult {
        page,
        statements_completed,
        continuation_guard,
        rerun_notice,
    }))
}

/// Executes one Explain request on a worker. The result is a bounded typed plan
/// (or `None` when cancelled); no grid page is produced or installed here.
/// Catch a panic anywhere in the worker's typed dispatch. The panic payload is
/// never inspected or logged; the caller receives a redacted failure it can
/// deliver through the normal app-thread settle path.
pub fn catch_worker_panic<T>(work: impl FnOnce() -> T) -> Result<T, WorkerPanic> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|_| WorkerPanic)
}

/// The one redacted message hosts may show for a caught worker panic.
pub fn worker_panic_message() -> &'static str {
    WORKER_PANIC_MESSAGE
}

/// Marker for a caught worker panic. Deliberately carries no payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerPanic;

/// Panic-safe wrapper for the query worker. Marks the token so the controller
/// can settle with panic-specific copy instead of a misleading SQL error.
pub fn execute_request_guarded(
    api: &dyn QueryApi,
    request: &QueryExecutionRequest,
) -> Result<Option<QueryRunResult>, ExplorerError> {
    match catch_worker_panic(|| execute_request(api, request)) {
        Ok(result) => result,
        Err(_) => {
            request.token.set_worker_panic();
            Err(ExplorerError::Explorer)
        }
    }
}

/// Panic-safe wrapper for the Explain worker.
pub fn execute_explain_request_guarded(
    api: &dyn QueryApi,
    request: &ExplainExecutionRequest,
) -> Result<Option<ExplainPlan>, ExplorerError> {
    match catch_worker_panic(|| execute_explain_request(api, request)) {
        Ok(result) => result,
        Err(_) => {
            request.token.set_worker_panic();
            Err(ExplorerError::Explorer)
        }
    }
}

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
        // A page-shape mismatch is a display failure, not a failed query. The
        // host maps its grid-shaping error onto this variant; blaming the SQL
        // would tell the user a successful query "could not be decoded".
        ExplorerError::QueryDecode => QUERY_PAGE_SHAPE_MESSAGE.into(),
        other => safe_error_message(other, engine),
    }
}

/// Explain is a read action with tighter policy than a plain query: ANALYZE
/// must not be presented as an ordinary "write is not allowed" run failure.
/// Phrases are kept so the banner classifier still finds the policy category.
fn explain_error_message(
    error: ExplorerError,
    access_mode: Option<ProfileAccessMode>,
    engine: ProfileEngine,
) -> String {
    match error {
        ExplorerError::InvalidQuery => match access_mode {
            Some(ProfileAccessMode::ReadOnly) => "Explain was refused: this connection is read-only. Only one read statement may be explained, and ANALYZE is limited to reads.".into(),
            _ => "Explain was refused: only one statement may be explained at a time, and USE is not allowed here — the database comes from the active tab.".into(),
        },
        ExplorerError::QueryDecode => {
            "The query plan could not be decoded. Retry the Explain.".into()
        }
        ExplorerError::OperationTimedOut => {
            "Explain timed out. Narrow the statement and try again.".into()
        }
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
    fn sent_sql_is_byte_identical_to_the_statements_the_worker_receives() {
        let mut controller = QueryConsoleController::new();
        let source = "  SELECT  1 ; \n\n  SELECT   2  ;  -- trailing comment  ";
        let request = match controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            source,
            0,
            StatementSelection::All,
            10,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let sent = request.sent_sql();
        assert_eq!(sent, request.statements.join("\n"));
        assert_eq!(controller.last_dispatched_sql(), Some(sent.as_str()));
        assert_eq!(sent, "SELECT  1\nSELECT   2");
        assert_ne!(sent, source, "the editor source includes text never sent");
        assert!(sent.contains("SELECT  1"), "inner spacing must survive");
        assert!(!sent.contains("trailing comment"));

        let mut controller = QueryConsoleController::new();
        let current = match controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            source,
            0,
            StatementSelection::Current,
            10,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(current.sent_sql(), current.statements[0]);
        assert_ne!(current.sent_sql(), source);
    }

    #[test]
    fn cancel_preserves_completed_statement_page_and_reports_partial_progress() {
        struct CancelAfterFirst {
            calls: Mutex<usize>,
            token: QueryExecutionToken,
        }
        impl QueryApi for CancelAfterFirst {
            fn execute_query(
                &self,
                _: String,
                _: String,
                _: QueryInput,
            ) -> Result<TablePageRecord, ExplorerError> {
                unreachable!("only the continuation boundary is used")
            }
            fn execute_query_continuation_detailed_with_run_token(
                &self,
                _: String,
                _: String,
                _: QueryInput,
                _: u64,
            ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
                let call = {
                    let mut calls = self.calls.lock().unwrap();
                    *calls += 1;
                    *calls
                };
                assert_eq!(call, 1, "no statement may start after the cancel");
                self.token.cancel();
                Ok(QueryContinuationStartOutcome::SinglePage {
                    page: bounded_page(7, false),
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

        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1; SELECT 2",
            0,
            StatementSelection::All,
            10,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let api = CancelAfterFirst {
            calls: Mutex::new(0),
            token: request.token.clone(),
        };
        let result = execute_request(&api, &request).unwrap().unwrap();
        assert_eq!(result.statements_completed, 1);
        assert_eq!(result.page.row_count, 7);
        let notice = result.rerun_notice.as_deref().unwrap();
        assert_eq!(notice, PARTIAL_RESULT_NOTICE);
        assert!(
            notice.contains("may still finish"),
            "the cancel must not claim the server work stopped"
        );
        controller.cancel();
        assert!(controller.accept_partial_result(request.generation, &result));
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));
        assert!(
            !controller.accept_partial_result(request.generation, &result),
            "the partial result is admitted once"
        );
    }

    #[test]
    fn cancel_before_any_statement_completes_has_no_partial_page_to_preserve() {
        struct AlreadyCancelled;
        impl QueryApi for AlreadyCancelled {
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
        }
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1; SELECT 2",
            0,
            StatementSelection::All,
            10,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        request.token.cancel();
        assert!(execute_request(&AlreadyCancelled, &request)
            .unwrap()
            .is_none());
    }

    #[test]
    fn page_shape_mismatch_is_not_reported_as_a_query_decode_failure() {
        let mut controller = QueryConsoleController::new();
        let request = dispatch_current(&mut controller, "SELECT 1");
        request.token.set_page_shape_failure();
        assert!(
            controller.accept_result(request.generation, Err(ExplorerError::QueryDecode)),
            "the query itself succeeded; only its page shape was unusable"
        );
        match controller.state() {
            QueryConsoleState::Failed { message, .. } => {
                assert_eq!(message, QUERY_PAGE_SHAPE_MESSAGE);
                assert!(!message.contains("could not be decoded"), "{message}");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            query_error_message(
                ExplorerError::QueryDecode,
                Some(ProfileAccessMode::ReadOnly),
                ProfileEngine::MySql
            ),
            QUERY_PAGE_SHAPE_MESSAGE
        );
        assert_eq!(
            safe_error_message(ExplorerError::QueryDecode, ProfileEngine::MySql),
            "Query result could not be decoded.",
            "the generic redacted mapping stays unchanged for other hosts"
        );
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

    fn dispatch_current(
        controller: &mut QueryConsoleController,
        sql: &str,
    ) -> QueryExecutionRequest {
        match controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            sql,
            0,
            StatementSelection::Current,
            25,
        ) {
            RunOutcome::Dispatched(request) => request,
            other => panic!("expected a dispatch, got {other:?}"),
        }
    }

    #[test]
    fn a_second_run_while_running_is_refused_without_superseding_the_first() {
        let mut controller = QueryConsoleController::new();
        let first = dispatch_current(&mut controller, "SELECT 1");
        let generation = controller.generation();
        let second = controller.prepare_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 2",
            0,
            StatementSelection::Current,
            25,
        );
        assert!(matches!(second, RunOutcome::AlreadyRunning { .. }));
        assert!(second.notice().unwrap().contains("already running"));
        assert_eq!(
            controller.generation(),
            generation,
            "no generation was burned"
        );
        assert!(!first.token.is_cancelled(), "the first run is still armed");
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Running { .. }
        ));
    }

    #[test]
    fn a_multi_statement_selection_reports_the_fallback_and_runs_the_current_statement() {
        let mut controller = QueryConsoleController::new();
        let source = "SELECT 1; SELECT 2";
        let outcome = controller.prepare_selection_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            source,
            0,
            source,
            25,
        );
        let notice = outcome.notice().expect("a fallback is visible").to_owned();
        assert!(notice.contains("more than one statement"), "{notice}");
        let request = outcome.request().expect("the fallback still runs SQL");
        assert_eq!(request.statements, vec!["SELECT 1".to_owned()]);
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Running {
                statement_count: 1,
                ..
            }
        ));

        let mut single = QueryConsoleController::new();
        let direct = single.prepare_selection_with_outcome(
            &context(ProfileAccessMode::ReadOnly),
            source,
            0,
            "SELECT 2",
            25,
        );
        assert!(direct.notice().is_none());
        assert_eq!(
            direct.request().unwrap().statements,
            vec!["SELECT 2".to_owned()]
        );
    }

    #[test]
    fn explain_settles_an_inflight_load_more_and_invalidates_the_stale_result() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        first_continuation_run(&mut controller, &api);
        let stale = controller.prepare_load_more().unwrap();
        assert!(controller.load_more_in_flight());

        let request = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1".into(),
            false,
        ) {
            PrepareExplain::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(controller.take_load_more_settled());
        assert!(!controller.load_more_in_flight());
        assert!(
            !controller.take_load_more_settled(),
            "the notice is one-shot"
        );
        assert!(stale.token.is_cancelled());
        assert!(!controller.accept_result(
            stale.generation,
            Ok(QueryRunResult {
                page: bounded_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            })
        ));
        assert_eq!(
            controller.take_explain_invalidation(),
            Some(ExplainInvalidation {
                sql: "SELECT 1".into(),
                had_result: true,
            })
        );
        assert!(controller.take_explain_invalidation().is_none());
        assert_eq!(request.sql, "SELECT 1");
    }

    #[test]
    fn tab_switch_session_carries_a_terminal_message_and_cancels_the_run() {
        let mut controller = QueryConsoleController::new();
        let first = dispatch_current(&mut controller, "SELECT 1");
        let session = controller.take_session();
        assert_eq!(
            session.terminal_message(),
            Some(TAB_SWITCH_CANCELLED_MESSAGE)
        );
        assert!(first.token.is_cancelled());
        assert!(matches!(session.state, QueryConsoleState::Cancelled { .. }));
        controller.restore_session(session);
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));
        assert!(!controller.load_more_in_flight());
    }

    #[test]
    fn a_stale_failed_continuation_cannot_settle_a_newer_run() {
        let mut controller = QueryConsoleController::new();
        let api = ContinuingApi::new();
        let first = first_continuation_run(&mut controller, &api);
        let page = controller.prepare_load_more().unwrap();
        let second = dispatch_current(&mut controller, "SELECT 2");
        assert!(!controller.is_current_run(first.generation));
        assert!(!controller.accept_failed_continuation(page.generation));
        assert!(controller.is_current_run(second.generation));
        assert!(controller.accept_failed_continuation(second.generation));
        assert!(!controller.is_current_run(second.generation));
    }

    struct PanicApi;
    impl QueryApi for PanicApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            _: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            panic!("simulated worker panic")
        }
        fn execute_query_continuation_detailed_with_run_token(
            &self,
            _: String,
            _: String,
            _: QueryInput,
            _: u64,
        ) -> Result<QueryContinuationStartOutcome, ExplorerError> {
            panic!("simulated worker panic")
        }
        fn execute_explain(
            &self,
            _: String,
            _: String,
            _: String,
            _: bool,
        ) -> Result<ExplainPlan, ExplorerError> {
            panic!("simulated worker panic")
        }
        fn complete_sql(
            &self,
            _: String,
            _: String,
            _: String,
            _: u64,
            _: Option<String>,
        ) -> Result<Vec<SqlCompletionRecord>, ExplorerError> {
            panic!("simulated worker panic")
        }
    }

    #[test]
    fn a_caught_query_worker_panic_settles_with_redacted_copy() {
        let mut controller = QueryConsoleController::new();
        let request = dispatch_current(&mut controller, "SELECT 1");
        let error = execute_request_guarded(&PanicApi, &request).unwrap_err();
        assert!(matches!(error, ExplorerError::Explorer));
        assert!(request.token.worker_panicked());
        assert!(controller.accept_result(request.generation, Err(error)));
        match controller.state() {
            QueryConsoleState::Failed { message, .. } => {
                assert_eq!(message, WORKER_PANIC_MESSAGE);
                assert!(!message.contains("simulated"), "{message}");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn a_caught_explain_worker_panic_settles_with_redacted_copy() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadOnly),
            "SELECT 1".into(),
            false,
        ) {
            PrepareExplain::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let error = execute_explain_request_guarded(&PanicApi, &request).unwrap_err();
        assert!(request.token.worker_panicked());
        assert!(controller.accept_explain_result(request.generation, Err(error)));
        assert_eq!(controller.explain_error(), Some(WORKER_PANIC_MESSAGE));
        assert!(!controller.explain_running());
    }

    #[test]
    fn explain_policy_errors_use_explain_specific_copy() {
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare_explain(
            &context(ProfileAccessMode::ReadOnly),
            "DELETE FROM t".into(),
            false,
        ) {
            PrepareExplain::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert!(
            controller.accept_explain_result(request.generation, Err(ExplorerError::InvalidQuery))
        );
        let message = controller.explain_error().unwrap();
        assert!(message.starts_with("Explain was refused:"), "{message}");
        assert!(!message.contains("including EXPLAIN ANALYZE"), "{message}");
        assert_eq!(
            controller.explain_failed_sql(),
            Some("DELETE FROM t"),
            "retry must target the failed SQL"
        );
        controller.dismiss_explain_error();
        assert!(controller.explain_error().is_none());
        assert!(controller.explain_failed_sql().is_none());
    }
}

#[cfg(test)]
mod boundary_and_copy_tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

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

    #[test]
    fn continuation_failures_and_execution_token_flags_roundtrip() {
        for failure in [
            ContinuationFailure::Expired,
            ContinuationFailure::Unknown,
            ContinuationFailure::RerunRequired,
        ] {
            let token = QueryExecutionToken::new();
            assert_eq!(token.continuation_failure(), None);
            token.set_continuation_failure(failure);
            assert_eq!(token.continuation_failure(), Some(failure));
            assert!(!failure.message().is_empty());
            assert!(!failure.message().contains("SELECT"));
        }
        let token = QueryExecutionToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
        assert!(!token.worker_panicked());
        token.set_worker_panic();
        assert!(token.worker_panicked());
        assert!(!token.page_shape_failed());
        token.set_page_shape_failure();
        assert!(token.page_shape_failed());
        assert!(!worker_panic_message().is_empty());
    }

    #[test]
    fn run_outcome_helpers_report_every_non_dispatch_branch() {
        let request = QueryExecutionRequest {
            generation: 11,
            profile_id: "profile".into(),
            database: "tenant".into(),
            statements: vec!["SELECT 1".into(), "SELECT 2".into()],
            row_limit: 25,
            token: QueryExecutionToken::new(),
            continuation: None,
        };
        assert_eq!(request.sent_sql(), "SELECT 1\nSELECT 2");

        let no_statements = RunOutcome::NoStatements;
        assert!(no_statements.notice().unwrap().contains("Place the caret"));
        assert!(no_statements.generation().is_none());
        assert!(no_statements.request().is_none());

        let running = RunOutcome::AlreadyRunning { generation: 4 };
        assert!(running.notice().unwrap().contains("already running"));
        assert_eq!(running.generation(), Some(4));
        assert!(running.request().is_none());

        let fallback = RunOutcome::FellBackToCurrent {
            generation: 5,
            request: request.clone(),
        };
        assert!(fallback.notice().unwrap().contains("caret"));
        assert_eq!(fallback.generation(), Some(5));
        assert_eq!(fallback.request().unwrap().generation, 11);

        let dispatched = RunOutcome::Dispatched(request);
        assert!(dispatched.notice().is_none());
        assert_eq!(dispatched.generation(), Some(11));
        assert!(dispatched.request().is_some());
    }

    /// Implements only the two required methods so the documented defaults are
    /// the code under test.
    struct MinimalApi;
    impl QueryApi for MinimalApi {
        fn execute_query(
            &self,
            _: String,
            _: String,
            input: QueryInput,
        ) -> Result<TablePageRecord, ExplorerError> {
            Ok(TablePageRecord {
                row_count: input.row_limit,
                ..bounded_page(input.row_limit, false)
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

    #[test]
    fn query_api_defaults_delegate_and_report_unsupported_boundaries() {
        let api = MinimalApi;
        let input = QueryInput {
            sql: "SELECT 1".into(),
            row_limit: 25,
        };
        let continuation = api
            .execute_query_continuation("p".into(), "d".into(), input.clone())
            .unwrap();
        assert!(continuation.guard.is_none());
        assert_eq!(continuation.page.row_count, 25);

        let with_token = api
            .execute_query_continuation_with_run_token("p".into(), "d".into(), input.clone(), 7)
            .unwrap();
        assert!(with_token.guard.is_none());

        let detailed = api
            .execute_query_continuation_detailed("p".into(), "d".into(), input.clone())
            .unwrap();
        assert!(matches!(
            detailed,
            QueryContinuationStartOutcome::SinglePage { .. }
        ));
        let detailed_with_token = api
            .execute_query_continuation_detailed_with_run_token(
                "p".into(),
                "d".into(),
                input.clone(),
                7,
            )
            .unwrap();
        assert!(matches!(
            detailed_with_token,
            QueryContinuationStartOutcome::SinglePage { .. }
        ));

        assert!(api.fetch_query_more(1, 25).is_err());
        assert!(matches!(
            api.fetch_query_more_detailed(1, 25),
            ContinuationFetchOutcome::Expired
        ));
        assert!(api
            .execute_explain("p".into(), "d".into(), "SELECT 1".into(), false)
            .is_err());
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ffi_query_api_returns_errors_without_a_live_database() {
        let dir = Scratch(std::env::temp_dir().join(format!(
            "mydbms-rune-query-ffi-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
        fs::create_dir_all(&dir.0).unwrap();
        let engine =
            ExplorerEngine::open(dir.0.join("state.sqlite").to_string_lossy().into_owned())
                .expect("local application state opens");
        let api = FfiQueryApi::new(&engine);
        let input = QueryInput {
            sql: "SELECT 1".into(),
            row_limit: 25,
        };
        assert!(api
            .execute_query("missing".into(), "missing".into(), input.clone())
            .is_err());
        assert!(api
            .execute_query_continuation("missing".into(), "missing".into(), input.clone())
            .is_err());
        assert!(api
            .execute_query_continuation_with_run_token(
                "missing".into(),
                "missing".into(),
                input.clone(),
                7,
            )
            .is_err());
        assert!(api
            .execute_query_continuation_detailed("missing".into(), "missing".into(), input.clone())
            .is_err());
        assert!(api
            .execute_query_continuation_detailed_with_run_token(
                "missing".into(),
                "missing".into(),
                input,
                7,
            )
            .is_err());
        assert!(api.fetch_query_more(7, 25).is_err());
        let _ = api.fetch_query_more_detailed(7, 25);
        assert!(api
            .execute_explain("missing".into(), "missing".into(), "SELECT 1".into(), false)
            .is_err());
        assert!(api
            .complete_sql(
                "missing".into(),
                "missing".into(),
                "SELECT".into(),
                999,
                None
            )
            .is_err());
    }

    #[test]
    fn every_redacted_query_error_has_distinct_actionable_copy() {
        let errors = [
            ExplorerError::InvalidProfile,
            ExplorerError::ProfileNotFound,
            ExplorerError::Persistence,
            ExplorerError::Connection,
            ExplorerError::Explorer,
            ExplorerError::OperationTimedOut,
            ExplorerError::Initialization,
            ExplorerError::ReadOnly,
            ExplorerError::InvalidCellUpdate,
            ExplorerError::InvalidRowDelete,
            ExplorerError::InvalidQuery,
            ExplorerError::QueryDecode,
            ExplorerError::RowCountMismatch,
            ExplorerError::InvalidConnectionTimeout,
        ];
        let mut messages = std::collections::HashSet::new();
        for (index, error) in errors.into_iter().enumerate() {
            let message = safe_error_message(error, ProfileEngine::MySql);
            assert!(messages.insert(message.clone()), "error #{index}");
            assert!(!message.contains("SELECT"));
            assert!(!message.contains("password"));
        }
        assert_ne!(
            safe_error_message(ExplorerError::Connection, ProfileEngine::D1),
            safe_error_message(ExplorerError::Connection, ProfileEngine::MySql)
        );
        assert_ne!(
            safe_error_message(ExplorerError::OperationTimedOut, ProfileEngine::D1),
            safe_error_message(ExplorerError::OperationTimedOut, ProfileEngine::MySql)
        );
        assert!(
            query_error_message(ExplorerError::QueryDecode, None, ProfileEngine::MySql)
                .contains("display")
        );
        assert!(explain_error_message(
            ExplorerError::OperationTimedOut,
            None,
            ProfileEngine::MySql
        )
        .contains("timed out"));
    }

    #[test]
    fn controller_accessors_settle_and_toggle_without_a_worker() {
        let mut controller = QueryConsoleController::new();
        assert_eq!(controller.state(), &QueryConsoleState::Idle);
        assert_eq!(controller.generation(), 0);
        assert!(controller.last_dispatched_sql().is_none());
        assert!(!controller.has_continuation());
        assert!(controller.continuation_context().is_none());
        assert!(controller.continuation_id().is_none());
        assert!(!controller.load_more_in_flight());
        assert!(!controller.take_load_more_settled());
        assert!(controller.take_explain_invalidation().is_none());
        assert!(!controller.is_current_run(0));
        assert!(!controller.accept_failed_continuation(0));

        controller.set_engine(ProfileEngine::D1);
        assert_eq!(controller.active_engine(), ProfileEngine::D1);
        let context = QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request = match controller.prepare(&context, "SELECT 1", 0, StatementSelection::All, 25)
        {
            PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(controller.generation(), request.generation);
        assert_eq!(controller.last_dispatched_sql(), Some("SELECT 1"));
        assert!(controller.is_current_run(request.generation));
        assert!(!controller.accept_failed_continuation(request.generation + 1));

        controller.load_more_in_flight = true;
        assert!(controller.load_more_in_flight());
        assert!(controller.accept_failed_continuation(request.generation));
        assert!(!controller.load_more_in_flight());
        controller.cancel();

        let request = match controller.prepare(&context, "SELECT 2", 0, StatementSelection::All, 25)
        {
            PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        controller.load_more_in_flight = true;
        controller.settle_unstarted_query("no worker");
        assert!(controller.take_load_more_settled());
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Failed { .. }
        ));
        controller.settle_worker_panic();
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Failed { .. }
        ));

        assert!(controller.explain_plan().is_none());
        assert!(!controller.explain_analyze());
        controller.set_explain_analyze(true);
        assert!(controller.explain_analyze());
        assert!(!controller.explain_visible());
        controller.set_explain_visible(true);
        assert!(controller.explain_visible());
        assert!(!controller.explain_running());
        assert_eq!(controller.explain_sql(), "");
        controller.settle_unstarted_explain("explain not dispatched");
        assert_eq!(controller.explain_error(), Some("explain not dispatched"));
        assert_eq!(controller.explain_failed_sql(), None);
        controller.dismiss_explain_error();
        assert!(controller.explain_error().is_none());
        assert!(controller.explain_failed_sql().is_none());
        assert!(!controller.explain_expanded(7));
        controller.toggle_explain_node(7);
        assert!(controller.explain_expanded(7));
        let _ = request;
    }

    #[test]
    fn guarded_workers_surface_panics_and_cancelled_explain_without_sql() {
        assert!(catch_worker_panic(|| -> () { panic!("secret SELECT") }).is_err());
        assert_eq!(catch_worker_panic(|| 7), Ok(7));

        struct PanickingApi;
        impl QueryApi for PanickingApi {
            fn execute_query(
                &self,
                _: String,
                _: String,
                _: QueryInput,
            ) -> Result<TablePageRecord, ExplorerError> {
                panic!("secret SELECT")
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
            fn execute_explain(
                &self,
                _: String,
                _: String,
                _: String,
                _: bool,
            ) -> Result<ExplainPlan, ExplorerError> {
                panic!("secret SELECT")
            }
        }
        let request = QueryExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            statements: vec!["SELECT 1".into()],
            row_limit: 25,
            token: QueryExecutionToken::new(),
            continuation: None,
        };
        let error = execute_request_guarded(&PanickingApi, &request).unwrap_err();
        assert!(matches!(error, ExplorerError::Explorer));
        assert!(request.token.worker_panicked());

        let explain = ExplainExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            sql: "SELECT 1".into(),
            analyze: false,
            token: QueryExecutionToken::new(),
        };
        explain.token.cancel();
        assert!(execute_explain_request(&MinimalApi, &explain)
            .unwrap()
            .is_none());

        let explain = ExplainExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            sql: "SELECT 1".into(),
            analyze: false,
            token: QueryExecutionToken::new(),
        };
        let error = execute_explain_request_guarded(&PanickingApi, &explain).unwrap_err();
        assert!(matches!(error, ExplorerError::Explorer));
        assert!(explain.token.worker_panicked());
    }
}
