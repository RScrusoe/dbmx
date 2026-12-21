//! Rune SQL console view and its deliberately small host integration contract.
//!
//! The view owns only editor/display state. A host supplies the active profile
//! context and handles worker dispatch/result installation; no engine or I/O
//! call is made from a Rune event callback.
//!
//! Host hookup:
//! 1. Add `query: QueryConsoleModel` to the persistent Rune app state and
//!    implement [`QueryConsoleHost`] by returning that model, the active
//!    profile/database/access mode, and host callbacks.
//! 2. In `dispatch_query`, spawn a worker, create `FfiQueryApi` from the host's
//!    `Arc<ExplorerEngine>`, and call `execute_request`. Marshal a successful
//!    `Some(result)` back through the app handle and call [`query_completed`]
//!    there. A `None` means cancellation; do not install a page.
//! 3. In `install_query_page`, prepare and install the returned bounded page
//!    in the existing host grid. Keep rendering that grid in the lower pane of
//!    the host's existing splitter; mount [`view`] in its editor pane.
//! 4. In `stop_query_worker`, cancel any host-owned task for that generation.
//!    The request token is also cancelled by the controller and prevents later
//!    statements from starting; an in-flight synchronous FFI call may finish.

use super::query_completion::{
    accept_selected, completion_row_key, handle_key, CompletionHost, CompletionState,
    COMPLETION_LIST_KEY,
};
#[cfg(test)]
use super::PrepareQuery;
use super::{
    explain_target, PrepareExplain, QueryConsoleController, QueryConsoleState, QueryContext,
    QueryExecutionRequest, QueryExecutionToken, QueryRunResult, RunOutcome, StatementSelection,
    MAX_QUERY_ROWS,
};
use crate::ai_context::{build_prompt, PromptContext};
use crate::grid::{inspector::InspectorValueStyle, GridState, HeaderSortScope};
use crate::query_history::{HistoryEntry, HistoryStatus, QueryHistory, SnippetDraft};
use rune::{
    col, el, row, text, Cx, El, Icon, Key, KeyEvent, LiveRegion, ScrollSpec, TextEdit, TextStyle,
    Tx,
};
use rune_kit::{
    Button, ButtonVariant, IconButton, IconButtonVariant, Kit, Menu, MenuItem, Placement, Select,
    TextInput,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

#[path = "sql_formatter.rs"]
pub(crate) mod sql_formatter;
#[path = "sql_highlighter.rs"]
mod sql_highlighter;

const ROW_LIMITS: [u32; 5] = [25, 50, 100, 200, MAX_QUERY_ROWS];
const EDITOR_TOOLS: [&str; 7] = [
    "Comment line (⌘/)",
    "Duplicate line (⇧⌥↓)",
    "Move line up (⌥↑)",
    "Move line down (⌥↓)",
    "Go to line (⌃G)",
    "Undo (⌘Z)",
    "Redo (⇧⌘Z)",
];
const IDLE_PROMPT: &str = "Write a query and press Command-Return";
const IDLE_PROMPT_SUGGESTIONS: &str =
    "Suggestions include keywords, tables, and columns of referenced tables.";
/// How long Stop keeps the server-side action available for the run it just
/// handed off, while the database call may still be in flight.
const SERVER_STOP_GRACE: Duration = Duration::from_secs(3);

/// SQL results are a read-only snapshot: a header action may reorder the
/// installed page in memory or clear that order, but must never re-run SQL to
/// change the order returned by the database.
pub fn query_sort_scope_allows(scope: HeaderSortScope) -> bool {
    matches!(scope, HeaderSortScope::CurrentPage | HeaderSortScope::Clear)
}

/// Footer segment for an active page-local query sort. Query results have no
/// database sort, so the label always states the scope explicitly.
pub fn query_sort_label(sort: Option<&my_dbms_ffi::TableSortInput>) -> Option<String> {
    let sort = sort?;
    let arrow = match sort.direction {
        my_dbms_ffi::TableSortDirection::Ascending => "↑",
        my_dbms_ffi::TableSortDirection::Descending => "↓",
    };
    Some(format!(" · {arrow} {} (page)", sort.column))
}

/// The status line summarizes the run; the row count lives once, in the
/// results footer, so it is not repeated here.
fn completion_message(statements: usize, has_more: bool) -> String {
    format!(
        "{} statement{} complete{}",
        statements,
        if statements == 1 { "" } else { "s" },
        if has_more { " · more available" } else { "" }
    )
}

/// Append the engine-measured elapsed time when a query result carries timing.
/// The three page metrics are the bounded timing the FFI exposes; their sum is
/// the elapsed time for the query. A result with no measured time stays unchanged.
fn completion_message_with_timing(message: String, page: &my_dbms_ffi::TablePageRecord) -> String {
    let elapsed_ms = page
        .connection_acquire_ms
        .saturating_add(page.metadata_ms)
        .saturating_add(page.query_decode_ms);
    if elapsed_ms == 0 {
        message
    } else {
        format!("{message} · {elapsed_ms} ms")
    }
}
static RUN_ICON: Icon = Icon {
    name: "query-run",
    view: 16.0,
    body: r#"<path d="M5 3.5v9l7-4.5-7-4.5Z" fill="currentColor"/>"#,
};

/// Swift shows "previous run" once a query has been submitted and the editor
/// has since been cleared. Kept as a pure function so the contract is testable
/// without a render runtime.
fn previous_run_hint(model: &QueryConsoleModel) -> Option<&'static str> {
    (!model.last_run_sql.is_empty() && model.editor.text.is_empty()).then_some("previous run")
}

fn idle_prompt(model: &QueryConsoleModel, running: bool) -> bool {
    !running && model.error.is_none() && (model.message == IDLE_PROMPT || model.message.is_empty())
}

/// Small renderer-owned activity indicator mounted beside an existing loading
/// label. The label remains the source of truth; this only shows while a
/// user-triggered operation is in flight. Under Reduce Motion a static ring is
/// rendered instead, with no loop registered on the animation clock.
pub(crate) fn activity_spinner(kit: &Kit, reduced: bool, key: &str) -> El {
    if reduced {
        el().key(format!("{key}-static"))
            .role("progressbar")
            .label("Loading")
            .size(12.0, 12.0)
            .radius(6.0)
            .border(1.5, kit.c.icon_muted)
    } else {
        rune_kit::Loader::new().size(12.0).build(kit).key(key)
    }
}

/// Last statement the Explain controls were resolved for. `view` runs every
/// frame, so the tokenizer/`query_is_read_only` scan is cached by an O(1)
/// editor revision and only repeats when the text or caret actually moves.
#[derive(Clone, Debug, Default)]
struct ExplainCache {
    revision: Option<EditorRevision>,
    sql: Option<String>,
}

/// O(1) change fingerprint of the SQL editor: the mutation counter maintained
/// by the edit paths plus the fields edits change without touching the text.
/// It never hashes the document, so a frame costs the same for a 20-byte query
/// and a 200 KB script.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct EditorRevision {
    edits: u64,
    bytes: usize,
    anchor: usize,
    focus: usize,
    focused: bool,
}

fn editor_revision(editor: &TextEdit, edits: u64) -> EditorRevision {
    EditorRevision {
        edits,
        bytes: editor.text.len(),
        anchor: editor.anchor,
        focus: editor.focus,
        focused: editor.focused,
    }
}

/// State a host embeds in its Rune application state. Keep this value alive
/// while switching destinations to preserve the user's draft and caret.
pub struct QueryConsoleModel {
    pub editor: TextEdit,
    /// Monotonic count of editor mutations. Every path that changes the text
    /// bumps it, so per-frame consumers can detect "unchanged" in O(1)
    /// instead of hashing the whole document.
    editor_edits: u64,
    /// Transient line number entry used by the editor's Go to line field. It
    /// intentionally stays in the tab model so focus survives a redraw, but
    /// is never sent to the engine or persisted.
    pub goto_line: TextEdit,
    pub row_limit: u32,
    /// Open state of the row-limit Select in the console header.
    pub row_limit_select_open: bool,
    /// Open state of the compact editor-tools menu.
    pub editor_tools_open: bool,
    /// Open state of the Run split-button's menu.
    pub run_menu_open: bool,
    /// Open state of the Explain split-button's menu.
    pub explain_menu_open: bool,
    /// Open state of the Export split-button's menu.
    pub export_menu_open: bool,
    /// Set when the installed result has exactly one `result` column.
    pub result_is_status_page: bool,
    /// SQL submitted by the last run. Kept so a cleared editor can still show
    /// the Swift "previous run" hint; never persisted or logged.
    pub last_run_sql: String,
    /// Exact editor text at the last run. `last_run_sql` is normalized statement
    /// text, so it cannot tell whether the draft still matches what was run.
    pub last_run_source: String,
    /// True when `last_run_sql` came from an explicit selection run rather than
    /// the statement under the caret. Drives the small "Selection" result chip.
    pub last_run_from_selection: bool,
    pub controller: QueryConsoleController,
    pub message: String,
    pub error: Option<String>,
    pub result_rows: usize,
    pub has_more: bool,
    /// True while a "Load more" page request is in flight. Keeps the action
    /// disabled and distinguishes its result from a fresh run's completion.
    pub load_more_in_flight: bool,
    /// Set when a continuation page fails for any non-Page reason. Load more
    /// stays disabled until a fresh run replaces the result.
    pub load_more_unavailable: bool,
    /// True only while the host installs a continuation page. A continuation
    /// replaces rows, not the user's find session, so the host keeps find open.
    pub installing_continuation_page: bool,
    /// Profiles whose server-stop was refused. Scoped per profile so a refusal
    /// on one connection never hides the action on another.
    pub server_cancel_unavailable: HashSet<String>,
    /// Generation handed to the engine by Stop before local cancel bumps it.
    pub server_cancel_fence_generation: Option<u64>,
    /// Short window after Stop while the server-stop action remains available.
    pub server_cancel_grace_until: Option<Duration>,
    pub active_token: Option<QueryExecutionToken>,
    pub completion: CompletionState,
    /// Monotonic instant the last run was dispatched. Consumed once when that
    /// run completes to derive the history entry's elapsed time.
    pub run_started_at: Option<Duration>,
    /// Connection context captured at dispatch, so a database switch during a
    /// run cannot file its history entry under the wrong database.
    pub last_run_context: Option<(String, String)>,
    /// Pending "save from history" flow. Holds the exact SQL bytes of the run
    /// the user chose; only the name is still missing.
    pub snippet_draft: Option<SnippetDraft>,
    pub snippet_name: TextEdit,
    pub snippet_error: Option<String>,
    /// The query-history row the roving group acts on. Clamped by the view when
    /// the list shrinks.
    pub history_highlight: usize,
    explain_cache: RefCell<ExplainCache>,
}

impl Default for QueryConsoleModel {
    fn default() -> Self {
        Self {
            editor: TextEdit::new(""),
            editor_edits: 0,
            goto_line: TextEdit::new(""),
            row_limit: 200,
            row_limit_select_open: false,
            editor_tools_open: false,
            run_menu_open: false,
            explain_menu_open: false,
            export_menu_open: false,
            result_is_status_page: false,
            last_run_sql: String::new(),
            last_run_source: String::new(),
            last_run_from_selection: false,
            controller: QueryConsoleController::new(),
            message: IDLE_PROMPT.into(),
            error: None,
            result_rows: 0,
            has_more: false,
            load_more_in_flight: false,
            load_more_unavailable: false,
            installing_continuation_page: false,
            server_cancel_unavailable: HashSet::new(),
            server_cancel_fence_generation: None,
            server_cancel_grace_until: None,
            active_token: None,
            completion: CompletionState::default(),
            run_started_at: None,
            last_run_context: None,
            snippet_draft: None,
            snippet_name: TextEdit::default(),
            snippet_error: None,
            history_highlight: 0,
            explain_cache: RefCell::new(ExplainCache::default()),
        }
    }
}

impl QueryConsoleModel {
    /// O(1) fingerprint of everything a frame depends on in the editor.
    pub fn editor_revision(&self) -> EditorRevision {
        editor_revision(&self.editor, self.editor_edits)
    }

    /// Record that the editor may have changed, then hand out the editor.
    /// Every text mutation goes through here (or [`Self::note_editor_changed`]),
    /// so revision-based caches never miss an edit.
    pub fn editor_edit_mut(&mut self) -> &mut TextEdit {
        self.editor_edits = self.editor_edits.wrapping_add(1);
        &mut self.editor
    }

    /// Record an editor change made through another borrow.
    pub fn note_editor_changed(&mut self) {
        self.editor_edits = self.editor_edits.wrapping_add(1);
    }

    /// Refresh the Explain/Analyze enablement only when the editor moved. The
    /// cache is derived purely from the editor, so recomputation is idempotent
    /// and safe even when a frame renders more than once.
    fn refresh_explain_cache(&self) {
        let revision = self.editor_revision();
        let mut cache = self.explain_cache.borrow_mut();
        if cache.revision == Some(revision) {
            return;
        }
        let sql = {
            let caret_utf16 = caret_utf16(&self.editor);
            explain_target(&self.editor.text, caret_utf16, StatementSelection::Current)
        };
        *cache = ExplainCache {
            revision: Some(revision),
            sql,
        };
    }
}

/// Host contract. `dispatch_query` must enqueue work off the UI thread and
/// later call `query_completed` on the Rune app thread. A successful page is
/// bounded by the request's row limit and should be handed to the host grid.
pub trait QueryConsoleHost: 'static {
    fn query_model(&self) -> &QueryConsoleModel;
    fn query_model_mut(&mut self) -> &mut QueryConsoleModel;
    fn query_context(&self) -> Option<QueryContext>;
    fn dispatch_query(&mut self, request: QueryExecutionRequest);
    fn stop_query_worker(&mut self, generation: u64);
    fn install_query_page(&mut self, page: my_dbms_ffi::TablePageRecord);

    /// Drop the installed result rows and their identity after a terminal
    /// failure. The default keeps hosts without a grid unchanged.
    fn clear_query_result(&mut self) {}

    /// Dispatch an EXPLAIN request off the UI thread, then call
    /// [`explain_completed`] on the Rune app thread. The default is a no-op so
    /// existing hosts compile unchanged; a host that mounts the plan view
    /// overrides this with the same worker pattern it uses for `dispatch_query`.
    fn dispatch_explain(&mut self, _request: super::ExplainExecutionRequest) {}

    /// Open a new SQL console tab with the exact SQL that produced the current
    /// result, prefilled but never run. The default no-op keeps existing hosts
    /// and tests unchanged; the app host routes this through tab creation.
    fn open_sql_in_new_console_tab(&mut self, _sql: String) {}

    /// Open the query-result export panel. `all_rows` exports the whole
    /// installed result; otherwise only the selected rows. The default no-op
    /// keeps hosts without an export surface unchanged.
    fn open_query_export(&mut self, _all_rows: bool) {}

    /// Explicit MySQL server-side stop for the active run. The host discovers
    /// the server connection id and issues the engine-owned KILL QUERY on a
    /// worker, then calls [`server_cancel_completed`]. The default no-op keeps
    /// existing hosts and tests unchanged.
    fn dispatch_stop_server_query(&mut self, _profile_id: String, _generation: u64) {}

    // Process-lifetime history hooks. Defaults keep existing hosts/tests
    // unchanged; the application host overrides them to own the bounded ring.
    fn record_query_history(&mut self, _entry: HistoryEntry) {}
    fn query_history(&self) -> Option<&QueryHistory> {
        None
    }
    fn query_history_open(&self) -> bool {
        false
    }
    fn set_query_history_open(&mut self, _open: bool) {}

    /// Persist a user-authored snippet. The default keeps existing hosts and
    /// tests unchanged; the application host routes this to the engine and
    /// refreshes its in-memory snippet catalog. SQL is never logged here.
    fn save_snippet(&mut self, _draft: SnippetDraft) -> Result<(), String> {
        Ok(())
    }

    /// Dismiss a presented completion popup when a run is dispatched. The
    /// default keeps hosts without a completion tier unchanged.
    fn dismiss_completion(&mut self) {}

    /// Give Escape to an app-owned layer above the SQL console (find, palette,
    /// inspector) before treating it as "stop the running query". The default
    /// preserves the existing editor behavior.
    fn route_editor_escape(&mut self, _tx: &mut Tx) -> bool {
        false
    }
}

/// Called by the host's worker completion trampoline on the Rune app thread.
/// Stale/cancelled results are ignored by the controller.
pub fn query_completed<H: QueryConsoleHost>(
    host: &mut H,
    generation: u64,
    result: Result<QueryRunResult, my_dbms_ffi::ExplorerError>,
) -> bool {
    let is_partial = result
        .as_ref()
        .ok()
        .and_then(|value| value.rerun_notice.as_deref())
        .is_some_and(|notice| notice.contains(crate::query::PARTIAL_RESULT_NOTICE));
    if is_partial {
        let Ok(value) = result else {
            return false;
        };
        if !host
            .query_model_mut()
            .controller
            .accept_partial_result(generation, &value)
        {
            return false;
        }
        let model = host.query_model_mut();
        model.load_more_in_flight = false;
        model.active_token = None;
        model.result_rows = value.page.row_count as usize;
        model.has_more = false;
        model.result_is_status_page = crate::query::is_statement_status_page(&value.page);
        model.load_more_unavailable = true;
        model.error = None;
        model.installing_continuation_page = false;
        // Cancel already told the user the run was stopped. Keep that notice
        // and add the worker's warning that the retained rows are partial.
        if let Some(notice) = &value.rerun_notice {
            let base = model.message.clone();
            model.message = if base.is_empty() {
                notice.clone()
            } else {
                format!("{base} · {notice}")
            };
        }
        host.install_query_page(value.page);
        return true;
    }
    let was_load_more = host.query_model().load_more_in_flight;
    let continuation_failure = if was_load_more {
        host.query_model()
            .active_token
            .as_ref()
            .and_then(|token| token.continuation_failure())
    } else {
        None
    };
    host.query_model_mut().load_more_in_flight = false;
    let (controller_result, completed) = match result {
        Ok(value) => (Ok(value.clone()), Some(value)),
        Err(error) => (Err(error), None),
    };
    if was_load_more && completed.is_none() {
        // A failed page request must not mark the successful run as failed or
        // discard the page already installed in the grid. Every non-Page
        // outcome also disables Load more until the user reruns.
        let message = continuation_failure
            .map(crate::query::ContinuationFailure::message)
            .unwrap_or("Could not load more rows.");
        let model = host.query_model_mut();
        model.load_more_unavailable = true;
        model.error = Some(message.to_owned());
        model.message = message.to_owned();
        // The failed page left both result gates armed. Clear them here: an
        // armed token reads as an in-flight query, which would pause browse
        // auto-refresh forever. The controller keeps its Succeeded state and
        // buffered continuation, and a late duplicate page is fenced off.
        model.active_token = None;
        model.controller.abandon_failed_continuation();
        return true;
    }
    let accepted = host
        .query_model_mut()
        .controller
        .accept_result(generation, controller_result);
    if !accepted {
        return false;
    }
    // Record exactly once, for a fresh run's terminal result only. A failed
    // "Load more" already returned above; a successful one reuses the run's
    // start/context (already consumed) and must not create a second entry.
    if !was_load_more {
        let model = host.query_model();
        if let (Some(started), Some((profile_id, database))) =
            (model.run_started_at, model.last_run_context.clone())
        {
            let elapsed_ms = crate::browse_refresh_host::monotonic_now()
                .saturating_sub(started)
                .as_millis()
                .min(u64::MAX as u128) as u64;
            let (status, row_count) = match &completed {
                Some(result) => (HistoryStatus::Success, result.page.row_count as usize),
                None => (HistoryStatus::Failure, 0),
            };
            host.record_query_history(HistoryEntry {
                sql: Arc::from(model.last_run_sql.as_str()),
                started_at: started,
                elapsed_ms,
                row_count,
                status,
                database,
                profile_id,
            });
            host.query_model_mut().run_started_at = None;
        }
    }
    {
        let model = host.query_model_mut();
        model.active_token = None;
        if let Some(result) = &completed {
            if !was_load_more {
                model.result_is_status_page = crate::query::is_statement_status_page(&result.page);
            }
            model.result_rows = result.page.row_count as usize;
            model.has_more = result.page.has_more;
            model.message = completion_message_with_timing(
                completion_message(result.statements_completed, model.has_more),
                &result.page,
            );
            model.error = None;
            model.load_more_unavailable = false;
            if let Some(notice) = &result.rerun_notice {
                model.message = format!("{} · {notice}", model.message);
            }
            model.installing_continuation_page = was_load_more;
        } else {
            if let QueryConsoleState::Failed { message, .. } = model.controller.state() {
                model.message = "Query could not run.".into();
                model.error = Some(message.clone());
            }
            // A terminal failure has no result: stale rows and result identity
            // must not survive underneath the error banner.
            model.result_rows = 0;
            model.has_more = false;
            model.result_is_status_page = false;
            model.last_run_sql.clear();
            model.last_run_from_selection = false;
            model.load_more_unavailable = false;
        }
    }
    if let Some(result) = completed {
        host.install_query_page(result.page);
    } else {
        host.clear_query_result();
    }
    host.query_model_mut().installing_continuation_page = false;
    true
}

/// Say the terminal outcome of a run in the window's live region: a one-shot
/// event for screen readers, not a row-count tick. Called after a completion
/// was accepted, so stale results never speak.
pub fn announce_query_outcome<H: QueryConsoleHost>(host: &H, tx: &mut Tx) {
    let model = host.query_model();
    if let Some(error) = model.error.as_deref() {
        tx.announce(
            format!("Query failed. {error}"),
            rune::LiveRegion::Assertive,
        );
    } else if !model.message.is_empty() {
        tx.announce(
            format!("Query finished. {}", model.message),
            rune::LiveRegion::Polite,
        );
    }
}

/// Called by the host's Explain worker on the Rune app thread. Stale/cancelled
/// plans are ignored by the controller; the plan is installed in memory only.
pub fn explain_completed<H: QueryConsoleHost>(
    host: &mut H,
    generation: u64,
    result: Result<my_dbms_ffi::ExplainPlan, my_dbms_ffi::ExplorerError>,
) {
    let model = host.query_model_mut();
    if model.controller.accept_explain_result(generation, result) {
        // The dispatch path sets a transient loading message. Clear it on
        // completion so the status row never looks stuck on "Analyzing…".
        model.message = if model.controller.explain_error().is_some() {
            "Query plan failed.".into()
        } else {
            "Query plan ready.".into()
        };
    }
}

/// Called by the host's server-stop worker on the Rune app thread. Stale
/// completions are ignored. A permission refusal or an invalid target hides
/// the action; neither path touches the token, the existing Cancel logic, or
/// the installed page.
pub fn server_cancel_completed<H: QueryConsoleHost>(
    host: &mut H,
    generation: u64,
    profile_id: String,
    result: Result<my_dbms_ffi::MysqlCancelOutcome, my_dbms_ffi::ExplorerError>,
) {
    {
        let model = host.query_model();
        let current = model.controller.generation();
        let handed_off = model.server_cancel_fence_generation == Some(generation);
        if generation != current && !handed_off {
            return;
        }
    }
    let model = host.query_model_mut();
    model.server_cancel_grace_until = None;
    model.server_cancel_fence_generation = None;
    match result {
        Ok(my_dbms_ffi::MysqlCancelOutcome::PermissionDenied)
        | Err(my_dbms_ffi::ExplorerError::InvalidQuery) => {
            model.server_cancel_unavailable.insert(profile_id);
            model.message = "Server-side stop is unavailable for this connection.".into();
        }
        Ok(my_dbms_ffi::MysqlCancelOutcome::Killed) => {
            model.message = "Stop on server was sent.".into();
        }
        Ok(my_dbms_ffi::MysqlCancelOutcome::AlreadyFinished) => {
            model.message = "The query had already finished on the server.".into();
        }
        Err(_) => {
            model.message = "Could not stop the query on the server.".into();
        }
    }
}

/// Builds a bounded, secret-free prompt for the installed query result. No
/// result or plan text is retained as a string in the model, so only `sql` and
/// the bounded completion metadata are supplied.
fn query_result_ai_prompt(model: &QueryConsoleModel) -> String {
    let mut details: Vec<(&str, String)> = Vec::new();
    details.push(("Row count", model.result_rows.to_string()));
    details.push(("Result", model.message.clone()));
    if let Some(error) = model.error.as_deref() {
        details.push(("Error", error.to_owned()));
    }
    if model.has_more {
        details.push((
            "Notice",
            "The result is bounded; more rows are available through Load more.".to_owned(),
        ));
    }
    let ctx = PromptContext {
        title: "Understand this query result",
        sql: Some(&model.last_run_sql),
        mode: None,
        details,
        raw: None,
        ask: "Explain what this query does in beginner terms, any performance concern, and 2-3 improvements.",
    };
    build_prompt(&ctx)
}

/// Single-line presentation of the exact run SQL. Only the display is bounded;
/// the label and tooltip keep the original bytes, and Copy uses them verbatim.
fn sql_result_preview(sql: &str) -> String {
    const PREVIEW_CHARS: usize = 120;
    let mut preview: String = sql
        .chars()
        .take(PREVIEW_CHARS)
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    if sql.chars().count() > PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

/// Open a new console tab with the exact SQL of the installed result. The new
/// tab owns only the text: no run is dispatched and no result is pinned.
pub fn open_in_new_console_tab<H: QueryConsoleHost>(host: &mut H) {
    let sql = host.query_model().last_run_sql.clone();
    if sql.is_empty() {
        return;
    }
    host.open_sql_in_new_console_tab(sql);
}

/// Opens a new console tab prefilled with caller-supplied SQL through the same
/// F-106 host hook. The F-045 single-statement/read gate is applied at this
/// seam, and nothing here dispatches a run or installs a result.
///
/// Returns `false` and opens nothing when the text is not one read statement.
pub fn open_prefilled_sql_in_new_console_tab<H: QueryConsoleHost>(
    host: &mut H,
    sql: String,
) -> bool {
    if !my_dbms_ffi::query_is_read_only(&sql) {
        return false;
    }
    host.open_sql_in_new_console_tab(sql);
    true
}

/// Full console view: editor pane, status line, SQL preview and plan. Mounted
/// by tests and by callers that own a single bounded pane.
pub fn view<H: QueryConsoleHost + CompletionHost>(host: &H, cx: &mut Cx<H>, kit: &Kit) -> El {
    console_view_inner(host, cx, kit, true)
}

/// Editor half of the console. The host mounts [`status_view`],
/// [`result_sql_view`], and the Explain plan in the results half, so neither the
/// SQL preview nor the plan can paint over the results grid.
pub fn editor_view<H: QueryConsoleHost + CompletionHost>(
    host: &H,
    cx: &mut Cx<H>,
    kit: &Kit,
) -> El {
    console_view_inner(host, cx, kit, false)
}

fn console_view_inner<H: QueryConsoleHost + CompletionHost>(
    host: &H,
    cx: &mut Cx<H>,
    kit: &Kit,
    include_status: bool,
) -> El {
    let mut layer = Vec::new();
    let model = host.query_model();
    let running = matches!(model.controller.state(), QueryConsoleState::Running { .. });
    let current_enabled =
        !running && !model.editor.text.trim().is_empty() && host.query_context().is_some();
    let all_enabled = current_enabled;
    let selection_enabled = current_enabled && model.editor.anchor != model.editor.focus;
    model.refresh_explain_cache();
    let explain_available = model.explain_cache.borrow().sql.is_some();
    let explain_enabled =
        current_enabled && explain_available && !model.controller.explain_running();
    let run_current = Button::new("Run")
        .variant(ButtonVariant::Submit)
        .icon(&RUN_ICON)
        .shortcut("cmd+return")
        .help("Run the statement at the cursor")
        .disabled(!current_enabled)
        .on_press(|host: &mut H| run(host, StatementSelection::Current))
        .build(kit)
        .key("query-run-current");
    let run_menu_trigger = IconButton::new(&rune_kit::glyphs::CHEVRON_DOWN)
        .variant(IconButtonVariant::Submit)
        .label("Run options")
        .help("More ways to run the SQL")
        .expanded(model.run_menu_open)
        .on_press(|host: &mut H| {
            let model = host.query_model_mut();
            model.run_menu_open = !model.run_menu_open;
        })
        .build(kit);
    // The toolbar sits at the bottom of the editor pane, so its menus open
    // upward: opening below would cross the splitter and paint under the
    // results status row.
    let run_menu = Menu::new("query-run-menu")
        .trigger(run_menu_trigger)
        .open(model.run_menu_open)
        .placement(Placement::TopStart)
        .min_width(220.0)
        .item(
            MenuItem::new("Run statement")
                .shortcut("⌘↵")
                .disabled(!current_enabled)
                .on_select(|host: &mut H| {
                    host.query_model_mut().run_menu_open = false;
                    run(host, StatementSelection::Current);
                }),
        )
        .item(
            MenuItem::new("Run file")
                .shortcut("⇧⌘↵")
                .disabled(!all_enabled)
                .on_select(|host: &mut H| {
                    host.query_model_mut().run_menu_open = false;
                    run(host, StatementSelection::All);
                }),
        )
        .item(
            MenuItem::new("Run selection")
                .disabled(!selection_enabled)
                .on_select(|host: &mut H| {
                    host.query_model_mut().run_menu_open = false;
                    run_selection(host);
                }),
        )
        .on_close(|host: &mut H| host.query_model_mut().run_menu_open = false)
        .build(kit, &mut layer);
    let stop = Button::new("Cancel")
        .variant(ButtonVariant::Neutral)
        .shortcut("cmd+period")
        .help("Cancel the running query")
        .on_press(|host: &mut H| stop(host))
        .build(kit)
        .key("query-stop");
    // Server-side stop is MySQL-only. It survives a brief handoff window after
    // Stop so a long SELECT can still be killed on the server, and a refusal is
    // scoped to the profile that produced it.
    let context = host.query_context();
    let profile_unavailable = context.as_ref().is_some_and(|current| {
        model
            .server_cancel_unavailable
            .contains(&current.profile_id)
    });
    let stop_grace = model
        .server_cancel_grace_until
        .is_some_and(|until| until > crate::browse_refresh_host::monotonic_now());
    let server_stop = ((running || stop_grace)
        && model.controller.active_engine() == my_dbms_ffi::ProfileEngine::MySql
        && !profile_unavailable
        && context.is_some())
    .then(|| {
        Button::new("Stop on server")
            .variant(ButtonVariant::Neutral)
            .help("Ask MySQL to kill the running query on the server")
            .on_press(|host: &mut H| stop_server(host))
            .build(kit)
            .key("query-stop-server")
    });
    let format = Button::new("Format")
        .variant(ButtonVariant::Neutral)
        .help("Format the SQL in the editor")
        .shortcut("cmd+shift+f")
        .disabled(model.editor.text.trim().is_empty() || running)
        .on_press(|host: &mut H| format_editor(host))
        .build(kit)
        .key("query-format");
    let editor_tools = Select::new("query-editor-tools", &EDITOR_TOOLS)
        .label("Editor tools")
        .placeholder("Edit")
        .width(106.0)
        .open(model.editor_tools_open)
        .on_toggle(|host: &mut H| {
            let model = host.query_model_mut();
            model.editor_tools_open = !model.editor_tools_open;
        })
        .on_close(|host: &mut H| host.query_model_mut().editor_tools_open = false)
        .on_choose(|host: &mut H, choice: &str, _| {
            host.query_model_mut().editor_tools_open = false;
            apply_editor_tool(host, choice);
        })
        .build(kit, &mut layer);
    let goto_line = TextInput::new(&model.goto_line)
        .label("Go to line")
        .placeholder("Go to line (⌃G)")
        .width(Some(112.0))
        .plain()
        .on_edit(|host: &mut H| &mut host.query_model_mut().goto_line)
        .on_key(|host: &mut H, event, tx| match event.key {
            Key::Enter => {
                goto_editor_line(host);
                true
            }
            // One contract for every text field: Escape first clears what the
            // field holds, then a second press releases focus to the editor.
            Key::Escape => {
                let field = &mut host.query_model_mut().goto_line;
                if !field.text.is_empty() {
                    field.replace_text("");
                } else {
                    field.focused = false;
                    tx.focus("sql-editor", false);
                }
                true
            }
            _ => false,
        })
        .build(kit)
        .key("query-goto-line");
    let row_limit_options = ROW_LIMITS.map(|limit| format!("Default limit: {limit}"));
    let current_limit = format!("Default limit: {}", model.row_limit);
    let limit = Select::new("query-row-limit", &row_limit_options)
        .label("Query row limit")
        .current(Some(current_limit.as_str()))
        .open(model.row_limit_select_open)
        .on_toggle(|host: &mut H| {
            let model = host.query_model_mut();
            model.row_limit_select_open = !model.row_limit_select_open;
        })
        .on_close(|host: &mut H| host.query_model_mut().row_limit_select_open = false)
        .on_choose(|host: &mut H, choice: &str, _| {
            let model = host.query_model_mut();
            if let Some(limit) = choice
                .strip_prefix("Default limit: ")
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|limit| ROW_LIMITS.contains(limit))
            {
                model.row_limit = limit;
            }
            model.row_limit_select_open = false;
        })
        .build(kit, &mut layer);
    let history_button = Button::new("History")
        .variant(ButtonVariant::Neutral)
        .help("Recent queries for this profile and database")
        .on_press(|host: &mut H| {
            let open = host.query_history_open();
            host.set_query_history_open(!open);
        })
        .build(kit)
        .key("query-history-open");
    let explain = Button::new("Explain")
        .variant(ButtonVariant::Neutral)
        .help("Show the query plan for the current statement")
        .shortcut("cmd+option+return")
        .disabled(!explain_enabled)
        .on_press(|host: &mut H| run_explain(host))
        .build(kit)
        .key("query-explain");
    let plan_visible = model.controller.explain_visible();
    let plan_available = model.controller.explain_plan().is_some();
    let explain_menu_trigger = IconButton::new(&rune_kit::glyphs::CHEVRON_DOWN)
        .variant(IconButtonVariant::Neutral)
        .label("Explain options")
        .help("Explain options")
        .expanded(model.explain_menu_open)
        .on_press(|host: &mut H| {
            let model = host.query_model_mut();
            model.explain_menu_open = !model.explain_menu_open;
        })
        .build(kit);
    let explain_menu = Menu::new("query-explain-menu")
        .trigger(explain_menu_trigger)
        .open(model.explain_menu_open)
        .placement(Placement::TopStart)
        .min_width(180.0)
        .item(
            MenuItem::new("Explain")
                .shortcut("⌥⌘↵")
                .disabled(!explain_enabled)
                .on_select(|host: &mut H| {
                    host.query_model_mut().explain_menu_open = false;
                    run_explain(host);
                }),
        )
        .item(
            MenuItem::new(if plan_visible {
                "Hide plan"
            } else {
                "Show plan"
            })
            .disabled(!plan_available)
            .on_select(|host: &mut H| {
                host.query_model_mut().explain_menu_open = false;
                toggle_plan_visible(host);
            }),
        )
        .on_close(|host: &mut H| host.query_model_mut().explain_menu_open = false)
        .build(kit, &mut layer);
    let export_primary = Button::new("Export")
        .variant(ButtonVariant::Neutral)
        .help("Export the query result")
        .disabled(model.result_rows == 0)
        .on_press(|host: &mut H| host.open_query_export(true))
        .build(kit)
        .key("query-export");
    let export_menu_trigger = IconButton::new(&rune_kit::glyphs::CHEVRON_DOWN)
        .variant(IconButtonVariant::Neutral)
        .label("Export options")
        .help("Export options")
        .expanded(model.export_menu_open)
        .on_press(|host: &mut H| {
            let model = host.query_model_mut();
            model.export_menu_open = !model.export_menu_open;
        })
        .build(kit);
    let export_menu = Menu::new("query-export-menu")
        .trigger(export_menu_trigger)
        .open(model.export_menu_open)
        .placement(Placement::TopStart)
        .min_width(200.0)
        .item(
            MenuItem::new("Export results…")
                .disabled(model.result_rows == 0)
                .on_select(|host: &mut H| {
                    host.query_model_mut().export_menu_open = false;
                    host.open_query_export(true);
                }),
        )
        .item(
            MenuItem::new("Export selected rows…").on_select(|host: &mut H| {
                host.query_model_mut().export_menu_open = false;
                host.open_query_export(false);
            }),
        )
        .on_close(|host: &mut H| host.query_model_mut().export_menu_open = false)
        .build(kit, &mut layer);
    let t = &kit.c;
    let context_label = host
        .query_context()
        .map(|context| {
            let access = if context.access_mode == my_dbms_ffi::ProfileAccessMode::ReadOnly {
                "Read only"
            } else {
                "Read/write"
            };
            format!("{} · {access}", context.database)
        })
        .unwrap_or_else(|| "Choose a profile and database".into());
    let status = status_view(host, cx, kit);
    let result_sql = result_sql_view(host, kit);

    // A completion row is 22 pt plus the 2 pt gap; 4 pt padding on each side.
    let completion_height = (model.completion.items.len().min(7) as f32 * 24.0 + 8.0).min(180.0);
    // Clamp the popup to the console/window, not to the editor's own scroll
    // viewport: the editor pane is deliberately short, while the popup may
    // overlay the results area below it.
    let completion_viewport = cx
        .window_layout("start-main-pane")
        .or_else(|| cx.window_layout("query-console"))
        .or_else(|| cx.window_layout("sql-editor-scroll"));
    let completion_position = match (
        cx.caret("sql-editor"),
        cx.window_layout("query-editor-frame"),
        completion_viewport,
    ) {
        (Some(caret), Some(frame), Some(viewport)) if model.completion.visible => Some(
            completion_placement(caret, frame, viewport, 320.0, completion_height),
        ),
        (None, Some(frame), Some(viewport)) if model.completion.visible => Some(
            // An unfocused editor has no drawn caret to read. Preserve a visible
            // completion state at the viewport's leading edge without estimating text metrics.
            completion_placement(
                [viewport[0], viewport[1], 0.0, 0.0],
                frame,
                viewport,
                320.0,
                completion_height,
            ),
        ),
        _ => None,
    };

    let run_split = row().center_y().gap(2.0).child(run_current).child(run_menu);
    let active_completion = (model.completion.visible && !model.completion.items.is_empty())
        .then(|| completion_row_key(model.completion.selected_index));
    let explain_split = row().center_y().gap(2.0).child(explain).child(explain_menu);
    let export_split = row()
        .center_y()
        .gap(2.0)
        .child(export_primary)
        .child(export_menu);
    let mut actions = row().center_y().gap(6.0).child(run_split);
    if running {
        actions = actions.child(stop);
    }
    if let Some(server_stop) = server_stop {
        actions = actions.child(server_stop);
    }
    let actions = actions
        .child(format)
        .child(explain_split)
        .child(export_split);
    // One row at every width: the toolbar scrolls horizontally rather than
    // wrapping, so the action order never jumps between rows.
    let toolbar = row()
        .key("query-toolbar")
        .w_full()
        .center_y()
        .gap(6.0)
        .scroll_x()
        .child(actions)
        .child(rune::spacer().grow(1.0))
        .child(editor_tools)
        .child(goto_line);

    let mut console = col()
        .key("query-console")
        .w_full()
        .h_full()
        .min_h(0.0)
        .gap(10.0)
        .padding(14.0)
        .fill(t.bg_base)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text("SQL console")
                        .role("heading")
                        .level(1)
                        .font(TextStyle::new(18.0, 650.0))
                        .color(t.text_base),
                )
                .child(
                    text(context_label)
                        .font(TextStyle::new(11.0, 450.0))
                        .color(t.text_muted),
                )
                .child(rune::spacer().grow(1.0))
                .child(if let Some(hint) = previous_run_hint(model) {
                    text(hint)
                        .key("query-previous-run-hint")
                        .font(crate::theme::text::small())
                        .color(t.text_faint)
                } else {
                    el().key("query-previous-run-hint-hidden").h(0.0)
                })
                .child(history_button)
                .child(limit),
        )
        .child(
            col()
                .key("query-editor-frame")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .padding(2.0)
                .radius(9.0)
                .fill(t.layer_01)
                .border(1.0, t.border_muted)
                .child(
                    col()
                        .key("sql-editor-scroll")
                        .w_full()
                        .h_full()
                        .min_h(0.0)
                        .padding(12.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .child(
                            rune::text_input(
                                &model.editor,
                                TextStyle::new(13.0, 450.0).mono().lh(20.0),
                            )
                            .key("sql-editor")
                            .active_descendant(active_completion.unwrap_or_default())
                            .w_full()
                            .spans(sql_highlighter::spans(&model.editor.text, kit.dark))
                            .color(t.text_base)
                            .caret(t.text_base, crate::theme::selection(kit))
                            .placeholder(
                                "-- Write SQL. ⌘↵ runs the statement at the cursor",
                                t.text_faint,
                            )
                            .on_edit(|host: &mut H| host.query_model_mut().editor_edit_mut())
                            // Rune's multiline paragraph submits plain Return by default.
                            // Keep the SQL editor multiline, while Command–Return follows
                            // the same current-statement action as the toolbar button.
                            .on_submit(|host: &mut H, _| {
                                host.query_model_mut().editor_edit_mut().insert("\n");
                            })
                            .on_input_key(|host: &mut H, event, tx| {
                                handle_editor_key(host, event, tx)
                            }),
                        ),
                )
                .child(
                    if let Some(placement) =
                        completion_position.filter(|p| p.width > 0.0 && p.height > 0.0)
                    {
                        completion_popup(host, kit, kit.dark)
                            .w(placement.width)
                            .max_h(placement.height)
                            .absolute(placement.x, placement.y)
                    } else {
                        col().key("query-completion-hidden").h(0.0)
                    },
                ),
        )
        .child(toolbar);
    if include_status {
        console = console.child(status).child(result_sql);
        // A standalone console owns one bounded pane, so the plan can live at
        // its bottom. A split host mounts the plan as a sibling of its own
        // results grid instead (never over it) from `editor_view`.
        console = console.child(super::explain_view::plan_view::<H>(host, kit));
    }
    rune_kit::root(console, layer)
}

/// The single phase-aware status / empty state row for the results pane.
/// Running and Error never fall back to the stale "no columns" copy.
pub fn status_view<H: QueryConsoleHost + CompletionHost>(
    host: &H,
    cx: &mut Cx<H>,
    kit: &Kit,
) -> El {
    let model = host.query_model();
    let running = matches!(model.controller.state(), QueryConsoleState::Running { .. });
    let t = &kit.c;
    if idle_prompt(model, running) {
        return row()
            .key("query-idle-prompt")
            .w_full()
            .center()
            .py(10.0)
            .child(
                col()
                    .center()
                    .gap(3.0)
                    .child(
                        text(IDLE_PROMPT)
                            .font(TextStyle::new(14.0, 430.0))
                            .color(t.text_muted),
                    )
                    .child(
                        text(IDLE_PROMPT_SUGGESTIONS)
                            .key("query-idle-prompt-suggestions")
                            .font(crate::theme::text::small())
                            .color(t.text_faint),
                    ),
            );
    }
    let status_color = if model.error.is_some() {
        t.danger.fg
    } else {
        t.text_muted
    };
    let mut status_row = row().w_full().center_y().gap(8.0).child(
        text(if running {
            "◌"
        } else if model.error.is_some() {
            "!"
        } else {
            "●"
        })
        .font(TextStyle::new(12.0, 650.0))
        .color(if running { t.text_accent } else { status_color }),
    );
    if running {
        status_row = status_row.child(activity_spinner(
            kit,
            cx.is_reduced_motion(),
            "query-running-spinner",
        ));
    }
    // A failed run's message is the only diagnosis the user gets, so keep a
    // few wrapped lines, expose the full text on hover, make it selectable and
    // offer explicit Copy / jump-to-line actions instead of one truncated line.
    let status_copy = model.error.as_deref().unwrap_or(&model.message);
    status_row = status_row.child(
        text(status_copy)
            .key("query-status-copy")
            .role(if model.error.is_some() {
                "alert"
            } else {
                "status"
            })
            .font(crate::theme::text::body())
            .color(status_color)
            .grow(1.0)
            .min_w(0.0)
            .wrap()
            .max_lines(3)
            .selectable(true)
            .help_when_truncated(status_copy),
    );
    if let Some(error) = model.error.as_deref() {
        let error_owned = error.to_owned();
        status_row = status_row.child(
            IconButton::new(&rune_theme_opencode::icons::COPY)
                .variant(IconButtonVariant::GhostMuted)
                .label("Copy error")
                .help("Copy the full error message")
                .on_press_tx(move |_: &mut H, tx: &mut Tx| {
                    tx.copy(error_owned.clone());
                    tx.announce("Copied the error message.", LiveRegion::Polite);
                })
                .build(kit)
                .key("query-copy-error"),
        );
        if let Some(line) = error_line_number(error) {
            status_row = status_row.child(
                Button::new(format!("Go to line {line}"))
                    .variant(ButtonVariant::Ghost)
                    .help("Put the editor caret on the line the database reported")
                    .on_press(move |host: &mut H| {
                        let Some(caret) =
                            line_start_for_number(&host.query_model().editor.text, line)
                        else {
                            return;
                        };
                        let model = host.query_model_mut();
                        model.editor.set_caret(caret);
                        model.editor.focused = true;
                        model.goto_line.focused = false;
                    })
                    .build(kit)
                    .key("query-error-jump"),
            );
        }
    }
    if model.result_is_status_page {
        status_row = status_row.child(
            text("Statement completed")
                .key("query-statement-status")
                .font(crate::theme::text::small())
                .color(t.text_faint)
                .padding(3.0)
                .radius(4.0)
                .fill(t.layer_01),
        );
    }
    if model.has_more || model.load_more_unavailable {
        status_row = status_row.child(
            Button::new("Load more")
                .variant(ButtonVariant::Neutral)
                .help("Fetch the next page of this query result")
                .disabled(
                    running
                        || model.load_more_in_flight
                        || model.load_more_unavailable
                        || !model.controller.has_continuation(),
                )
                .on_press(|host: &mut H| load_more(host))
                .build(kit)
                .key("query-load-more"),
        );
    }
    status_row
}

/// The SQL preview strip was removed at the user's request: the SQL is already
/// visible in the editor. Keep a zero-height sentinel so existing callers and
/// element-tree readers still see "no SQL strip" without any chrome.
pub fn result_sql_view<H: QueryConsoleHost>(_host: &H, _kit: &Kit) -> El {
    el().key("query-result-sql-hidden").h(0.0)
}

/// Insert a historical statement after the statement under the caret, with
/// exactly one empty line between it and the inserted SQL. Returns the new
/// caret byte offset so callers can leave the user at the end of the insertion.
pub(crate) fn history_insert_text(source: &str, caret: usize, sql: &str) -> (String, usize) {
    let parts = crate::query_statement::statements(source);
    let caret = caret.min(source.len());
    let end = parts
        .iter()
        .find(|part| caret >= part.byte_range.start && caret < part.byte_range.end)
        .or_else(|| parts.iter().find(|part| part.byte_range.start >= caret))
        .map_or(source.len(), |part| part.byte_range.end);

    let before = &source[..end];
    let after = &source[end..];
    let mut output = String::with_capacity(source.len() + sql.len() + 4);
    output.push_str(before);
    if !before.is_empty() && !output.ends_with("\n\n") {
        if output.ends_with('\n') {
            output.push('\n');
        } else {
            output.push_str("\n\n");
        }
    }
    let inserted_at = output.len();
    output.push_str(sql);
    output.push_str(after);
    (output, inserted_at + sql.len())
}

/// Load a historical statement into the editor after the current statement
/// without running it and without disturbing the rest of the editor's text.
pub(crate) fn insert_history_sql<H: QueryConsoleHost>(host: &mut H, sql: String) {
    let model = host.query_model_mut();
    let caret = model.editor.focus;
    let source = model.editor.text.clone();
    let (text, caret) = history_insert_text(&source, caret, &sql);
    model.editor_edit_mut().replace_text(text);
    model.editor.set_caret(caret);
    model.editor.focused = true;
    host.set_query_history_open(false);
}

/// Re-run a historical statement through the exact same path as a manual Run:
/// the editor is replaced with the stored SQL and `run` re-splits it with
/// `query_statement::statements` before the engine's single-statement gate and
/// statement policy are applied. Nothing is dispatched directly from history.
pub(crate) fn rerun_history_sql<H: QueryConsoleHost>(host: &mut H, sql: String) {
    host.query_model_mut().editor = TextEdit::new(sql);
    host.query_model_mut().note_editor_changed();
    host.set_query_history_open(false);
    run(host, StatementSelection::All);
}

/// Keys of one query-history row. Up, Down, Home and End record the roving
/// index and let Rune's focus group move; the row's actions are its own keys
/// (Enter insert, Cmd-Enter rerun, Cmd-C copy, Cmd-S save as snippet).
fn history_row_key<H: QueryConsoleHost>(
    host: &mut H,
    index: usize,
    count: usize,
    sql: &str,
    copy_text: &str,
    event: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if count == 0 {
        return false;
    }
    if event.mods.cmd {
        if event.mods.shift && event.is_command('s') && !event.mods.alt && !event.mods.ctrl {
            begin_save_snippet(host, sql);
            return true;
        }
        if !event.mods.shift && !event.mods.alt && !event.mods.ctrl {
            if matches!(&event.key, Key::Enter) {
                rerun_history_sql(host, sql.to_owned());
                return true;
            }
            if event.is_command('c') {
                tx.copy(copy_text.to_owned());
                return true;
            }
        }
        return false;
    }
    if event.mods.ctrl || event.mods.alt || event.mods.logo {
        return false;
    }
    let last = count - 1;
    match &event.key {
        Key::Up | Key::Down | Key::Home | Key::End => {
            let next = match &event.key {
                Key::Home => 0,
                Key::End => last,
                Key::Up => index.saturating_sub(1),
                _ => (index + 1).min(last),
            };
            host.query_model_mut().history_highlight = next;
            false
        }
        Key::PageUp | Key::PageDown => {
            let next = if matches!(&event.key, Key::PageUp) {
                index.saturating_sub(10)
            } else {
                (index + 10).min(last)
            };
            host.query_model_mut().history_highlight = next;
            tx.focus(format!("query-history-row-{next}"), false);
            true
        }
        Key::Enter => {
            insert_history_sql(host, sql.to_owned());
            true
        }
        _ => false,
    }
}

/// Load a saved snippet into the console and run it through the exact same
/// single-statement gate and controller/policy path as a manual Run. The SQL
/// bytes are validated before anything reaches `dispatch_query`; a multi-line
/// snippet is still one statement, and a multi-statement snippet is refused.
pub(crate) fn run_snippet_sql<H: QueryConsoleHost>(host: &mut H, sql: String) {
    host.dismiss_completion();
    let Some(statement) = crate::query_statement::single_statement(&sql) else {
        let model = host.query_model_mut();
        model.error = Some("Snippets must contain exactly one statement.".into());
        model.message = "Snippet was not run.".into();
        return;
    };
    let mut editor = TextEdit::new(sql);
    editor.focused = true;
    host.query_model_mut().editor = editor;
    host.query_model_mut().note_editor_changed();
    host.set_query_history_open(false);
    let Some(context) = host.query_context() else {
        let model = host.query_model_mut();
        model.error = Some("Choose a connected profile and database first.".into());
        return;
    };
    let row_limit = host.query_model().row_limit;
    match host.query_model_mut().controller.prepare_with_outcome(
        &context,
        &statement,
        0,
        StatementSelection::All,
        row_limit,
    ) {
        RunOutcome::NoStatements => {
            host.query_model_mut().error =
                Some("Snippets must contain exactly one statement.".into());
        }
        RunOutcome::AlreadyRunning { .. } => {
            let model = host.query_model_mut();
            model.message = "A query is already running — wait for it or press Cancel.".into();
            model.error = None;
        }
        RunOutcome::Dispatched(request) | RunOutcome::FellBackToCurrent { request, .. } => {
            dispatch_prepared(host, request, false, None, &context);
        }
    }
}

/// Open the naming prompt for a statement already visible in history. The SQL
/// is carried over as the exact stored bytes, never normalized or logged.
pub(crate) fn begin_save_snippet<H: QueryConsoleHost>(host: &mut H, sql: &str) {
    let model = host.query_model_mut();
    model.snippet_draft = Some(SnippetDraft::new(sql.to_owned()));
    model.snippet_name = TextEdit::default();
    model.snippet_name.focused = true;
    model.snippet_error = None;
}

fn commit_save_snippet<H: QueryConsoleHost>(host: &mut H) {
    let Some(mut draft) = host.query_model().snippet_draft.clone() else {
        return;
    };
    draft.name = host.query_model().snippet_name.text.clone();
    if let Some(error) = draft.validation_error() {
        host.query_model_mut().snippet_error = Some(error.into());
        return;
    }
    match host.save_snippet(draft) {
        Ok(()) => {
            let model = host.query_model_mut();
            model.snippet_draft = None;
            model.snippet_error = None;
        }
        Err(message) => host.query_model_mut().snippet_error = Some(message),
    }
}

fn cancel_save_snippet<H: QueryConsoleHost>(host: &mut H) {
    let model = host.query_model_mut();
    model.snippet_draft = None;
    model.snippet_error = None;
}

/// Small naming prompt layered over the history modal. This is the same
/// text-input + modal pattern used elsewhere in the shell; the stored SQL is
/// already fixed in the draft and is never rendered or logged here.
fn snippet_name_modal<H: QueryConsoleHost>(host: &H, kit: &Kit) -> El {
    let c = &kit.c;
    let input = TextInput::new(&host.query_model().snippet_name)
        .label("Snippet name")
        .placeholder("Name this snippet")
        .height(40.0)
        .width(None)
        .plain()
        .on_edit(|host: &mut H| &mut host.query_model_mut().snippet_name)
        .on_key(|host: &mut H, event, _tx| match event.key {
            Key::Enter => {
                commit_save_snippet(host);
                true
            }
            Key::Escape => {
                cancel_save_snippet(host);
                true
            }
            _ => false,
        })
        .build(kit)
        .key("snippet-name-input");

    let mut card = col()
        .key("snippet-name-card")
        .role("dialog")
        .label("Save as snippet")
        .w(380.0)
        .max_w(420.0)
        .padding(16.0)
        .gap(10.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .shadow(18.0, 36.0, c.scrim.alpha(0.45))
        .child(
            text("Save as snippet")
                .font(crate::theme::text::heading())
                .color(c.text_base),
        )
        .child(
            text("Only the name and the exact SQL from history are stored.")
                .font(crate::theme::text::small())
                .color(c.text_muted),
        )
        .child(input);
    if let Some(error) = host.query_model().snippet_error.clone() {
        card = card.child(
            text(error)
                .font(crate::theme::text::small())
                .color(c.danger.fg)
                .label("Snippet was not saved"),
        );
    }
    let actions = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(rune::spacer().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Neutral)
                .on_press(|host: &mut H| cancel_save_snippet(host))
                .build(kit)
                .key("snippet-name-cancel"),
        )
        .child(
            Button::new("Save snippet")
                .variant(ButtonVariant::Submit)
                .on_press(|host: &mut H| commit_save_snippet(host))
                .build(kit)
                .key("snippet-name-save"),
        );
    card.child(actions)
        .focus_return("query-history-open")
        .modal(true, |host: &mut H| cancel_save_snippet(host))
}

/// Mount as a full-window modal overlay above the workspace.
pub fn history_view<H: QueryConsoleHost>(host: &H, kit: &Kit) -> El {
    let c = &kit.c;
    let context = host.query_context();
    let entries: Vec<&HistoryEntry> = match &context {
        Some(context) => host
            .query_history()
            .map(|history| {
                history
                    .recent(&context.profile_id, &context.database)
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let context_label = context
        .as_ref()
        .map(|context| format!("{} · {}", context.profile_id, context.database))
        .unwrap_or_else(|| "no active connection".into());

    let close = Button::new("Close")
        .variant(ButtonVariant::Ghost)
        .on_press(|host: &mut H| host.set_query_history_open(false))
        .build(kit)
        .key("query-history-close");
    let header = row()
        .w_full()
        .center_y()
        .gap(10.0)
        .child(
            text("Query history")
                .font(crate::theme::text::heading())
                .color(c.text_base),
        )
        .child(
            text(context_label)
                .font(TextStyle::new(11.0, 450.0))
                .color(c.text_muted),
        )
        .child(rune::spacer().grow(1.0))
        .child(close);

    let mut list = col()
        .key("query-history-list")
        .role("list")
        .label("Query history")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(4.0)
        .padding(2.0)
        // One roving group: the list is one Tab stop and each row's actions
        // are its own keys, not four more stops per entry.
        .focus_group()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_fade(rune::ScrollFade::strength(16.0));
    if entries.is_empty() {
        list = list.child(
            col()
                .key("query-history-empty")
                .w_full()
                .center()
                .gap(6.0)
                .child(
                    text("No queries yet")
                        .font(TextStyle::new(14.0, 620.0))
                        .color(c.text_base),
                )
                .child(
                    text("Completed queries appear here for this profile and database.")
                        .font(crate::theme::text::small())
                        .color(c.text_muted),
                ),
        );
    }
    let history_busy = matches!(
        host.query_model().controller.state(),
        QueryConsoleState::Running { .. }
    );
    let entry_count = entries.len();
    let highlighted = host
        .query_model()
        .history_highlight
        .min(entry_count.saturating_sub(1));
    for (index, entry) in entries.iter().enumerate() {
        let preview = entry.preview(72);
        let status_color = match entry.status {
            HistoryStatus::Success => c.success.fg,
            HistoryStatus::Failure => c.danger.fg,
            HistoryStatus::Cancelled => c.warning.fg,
        };
        let meta = format!(
            "{} · {} ms · {} {}",
            entry.status.label(),
            entry.elapsed_ms,
            entry.row_count,
            if entry.row_count == 1 { "row" } else { "rows" }
        );
        let insert_sql = entry.sql.clone();
        let rerun_sql = entry.sql.clone();
        let copy_entry = (*entry).clone();
        let save_sql = entry.sql.clone();
        let row_sql = entry.sql.clone();
        let row_copy_text = entry.copy_text().to_owned();
        let mut details = col()
            .grow(1.0)
            .min_w(0.0)
            .child(
                text(preview)
                    .font(TextStyle::new(12.0, 450.0).mono())
                    .color(c.text_base)
                    .min_w(0.0)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                text(meta)
                    .font(crate::theme::text::small())
                    .color(status_color)
                    .min_w(0.0)
                    .shrink()
                    .truncate_fade(),
            );
        if entry.is_truncated() {
            details = details.child(
                text("Long statement shortened for storage.")
                    .key(format!("query-history-truncated-{index}"))
                    .font(crate::theme::text::small())
                    .color(c.text_faint)
                    .min_w(0.0)
                    .shrink()
                    .truncate_fade(),
            );
        }
        list = list.child(
            row()
                .key(format!("query-history-row-{index}"))
                .w_full()
                .center_y()
                .gap(8.0)
                .padding(8.0)
                .radius(6.0)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .focusable(true)
                .focus_selected(index == highlighted)
                .on_key(move |host: &mut H, event: &KeyEvent, tx: &mut Tx| {
                    history_row_key(
                        host,
                        index,
                        entry_count,
                        &row_sql,
                        &row_copy_text,
                        event,
                        tx,
                    )
                })
                .child(details)
                .child(
                    Button::new("Insert")
                        .variant(ButtonVariant::Ghost)
                        .disabled(history_busy)
                        .help("Load this SQL into the editor")
                        .on_press(move |host: &mut H| {
                            insert_history_sql(host, insert_sql.to_string())
                        })
                        .build(kit)
                        .key(format!("query-history-insert-{index}"))
                        // Pointer-only: Enter on the row inserts.
                        .focusable(false),
                )
                .child(
                    Button::new("Run again")
                        .variant(ButtonVariant::Ghost)
                        .disabled(history_busy)
                        .help("Validate and run this statement again")
                        .on_press(move |host: &mut H| {
                            rerun_history_sql(host, rerun_sql.to_string())
                        })
                        .build(kit)
                        .key(format!("query-history-rerun-{index}"))
                        .focusable(false),
                )
                .child(
                    Button::new("Copy")
                        .variant(ButtonVariant::Ghost)
                        .help("Copy the exact SQL")
                        .on_press_tx(move |_: &mut H, tx: &mut Tx| {
                            tx.copy(copy_entry.copy_text().to_owned())
                        })
                        .build(kit)
                        .key(format!("query-history-copy-{index}"))
                        .focusable(false),
                )
                .child(
                    Button::new("Save as snippet…")
                        .variant(ButtonVariant::Ghost)
                        .help("Save this exact SQL as a named snippet")
                        .on_press(move |host: &mut H| begin_save_snippet(host, &save_sql))
                        .build(kit)
                        .key(format!("query-history-save-{index}"))
                        .focusable(false),
                ),
        );
    }

    let card = col()
        .key("query-history-card")
        .w(640.0)
        .max_w(640.0)
        .h(460.0)
        .max_h(460.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .shadow(18.0, 36.0, c.scrim.alpha(0.45))
        .child(header)
        .child(rune::el().w_full().h(1.0).fill(c.border_muted))
        .child(list)
        .focus_return("query-history-open")
        .modal(true, |host: &mut H| host.set_query_history_open(false));

    let overlay = col()
        .key("query-history-overlay")
        .w_full()
        .h_full()
        .center()
        .padding(32.0)
        .fill(c.scrim.alpha(0.42))
        .child(card);
    if host.query_model().snippet_draft.is_some() {
        overlay.child(snippet_name_modal::<H>(host, kit))
    } else {
        overlay
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CompletionPlacement {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

/// Convert Rune's shaped caret (window coordinates) into the editor frame's
/// local coordinates, then keep the popup inside the visible viewport. The
/// frame is only the coordinate origin: the popup may extend past it over the
/// results below, so the viewport (console or window), not the frame, bounds it.
fn completion_placement(
    caret: [f32; 4],
    frame: [f32; 4],
    viewport: [f32; 4],
    desired_width: f32,
    desired_height: f32,
) -> CompletionPlacement {
    let left = viewport[0];
    let top = viewport[1];
    let right = viewport[0] + viewport[2];
    let bottom = viewport[1] + viewport[3];
    let width = desired_width.max(0.0).min((right - left).max(0.0));
    let height_limit = desired_height.max(0.0).min((bottom - top).max(0.0));
    let below = (bottom - (caret[1] + caret[3]).max(top)).max(0.0);
    let above = (caret[1].min(bottom) - top).max(0.0);
    let use_below = below >= height_limit || below >= above;
    let height = height_limit.min(if use_below { below } else { above });
    let x = (caret[0] - frame[0]).clamp(left - frame[0], right - frame[0] - width);
    let desired_y = if use_below {
        caret[1] + caret[3]
    } else {
        caret[1] - height
    };
    let y = (desired_y - frame[1]).clamp(top - frame[1], bottom - frame[1] - height);
    CompletionPlacement {
        x,
        y,
        width,
        height,
    }
}

/// Completion labels use the Swift editor's kind colors: pink for keywords,
/// blue for tables, primary text for columns. Dark/light variants track the
/// system colors so the popup stays legible in both themes.
fn completion_label_color(
    kind: my_dbms_ffi::SqlCompletionKind,
    dark: bool,
    primary: rune::Color,
) -> rune::Color {
    let rgb = match (kind, dark) {
        (my_dbms_ffi::SqlCompletionKind::Keyword, true) => "#FF375F",
        (my_dbms_ffi::SqlCompletionKind::Keyword, false) => "#FF2D55",
        (my_dbms_ffi::SqlCompletionKind::Table, true) => "#0A84FF",
        (my_dbms_ffi::SqlCompletionKind::Table, false) => "#007AFF",
        (my_dbms_ffi::SqlCompletionKind::Column, _) => return primary,
    };
    crate::theme::try_color(rgb).unwrap_or(primary)
}

fn completion_popup<H: QueryConsoleHost + CompletionHost>(host: &H, kit: &Kit, dark: bool) -> El {
    let state = &host.query_model().completion;
    if !state.visible || state.items.is_empty() {
        return col().key("query-completion-hidden").h(0.0);
    }
    let t = &kit.c;
    // Swift mounts every suggestion in an NSScrollView and reveals the
    // selected row. Bound the popup to roughly the Swift panel's 320x180 and
    // let Rune scroll the overflow rather than hiding items past row six.
    let mut popup = col()
        .key(COMPLETION_LIST_KEY)
        .role("listbox")
        .label("SQL suggestions")
        .w(320.0)
        .min_h(0.0)
        .max_h(180.0)
        .padding(4.0)
        .radius(7.0)
        .fill(t.layer_02)
        .border(1.0, t.border_muted)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (index, item) in state.items.iter().enumerate() {
        let selected = index == state.selected_index;
        let label = item.label.clone();
        let detail = item.detail.clone();
        let color = completion_label_color(item.kind, dark, t.text_base);
        popup = popup.child(
            row()
                .key(completion_row_key(index))
                .role("option")
                .label(if detail.is_empty() {
                    label.clone()
                } else {
                    format!("{label}, {detail}")
                })
                .w_full()
                .h(22.0)
                .center_y()
                .gap(10.0)
                .px(7.0)
                .radius(4.0)
                .fill(if selected { t.layer_03 } else { t.layer_02 })
                .child(
                    text(label)
                        .font(TextStyle::new(12.0, 550.0).mono())
                        .color(color),
                )
                .child(
                    text(detail)
                        .font(crate::theme::text::small())
                        .color(t.text_faint),
                )
                .on_press(move |host: &mut H| {
                    host.query_model_mut().completion.select_row(index);
                })
                .on_double_press(move |host: &mut H| {
                    host.query_model_mut().completion.select_row(index);
                    accept_selected(host);
                }),
        );
    }
    popup
}

/// Install the shared run state for a prepared request. Kept in one place so
/// Run, Run selection and history/snippet re-runs cannot drift on tokens,
/// generations or the exact SQL shown by the preview.
fn dispatch_prepared<H: QueryConsoleHost>(
    host: &mut H,
    request: QueryExecutionRequest,
    from_selection: bool,
    notice: Option<&str>,
    context: &QueryContext,
) {
    let model = host.query_model_mut();
    model.active_token = Some(request.token.clone());
    model.last_run_sql = request.sent_sql();
    model.last_run_source = model.editor.text.clone();
    model.last_run_from_selection = from_selection;
    model.run_started_at = Some(crate::browse_refresh_host::monotonic_now());
    model.last_run_context = Some((context.profile_id.clone(), context.database.clone()));
    model.message = notice
        .map(|notice| format!("Running query… · {notice}"))
        .unwrap_or_else(|| "Running query…".into());
    model.error = None;
    model.load_more_in_flight = false;
    model.load_more_unavailable = false;
    model.server_cancel_unavailable.clear();
    host.dispatch_query(request);
}

fn run<H: QueryConsoleHost>(host: &mut H, selection: StatementSelection) {
    host.dismiss_completion();
    let Some(context) = host.query_context() else {
        let model = host.query_model_mut();
        model.error = Some("Choose a connected profile and database first.".into());
        return;
    };
    let (caret_utf16, row_limit, source) = {
        let model = host.query_model();
        (
            caret_utf16(&model.editor),
            model.row_limit,
            model.editor.text.clone(),
        )
    };
    match host.query_model_mut().controller.prepare_with_outcome(
        &context,
        &source,
        caret_utf16,
        selection,
        row_limit,
    ) {
        RunOutcome::AlreadyRunning { .. } => {
            let model = host.query_model_mut();
            model.message = "A query is already running — wait for it or press Cancel.".into();
            model.error = None;
        }
        RunOutcome::NoStatements => {
            let model = host.query_model_mut();
            model.message = "Place the caret in a SQL statement to run it.".into();
            model.error = None;
        }
        RunOutcome::Dispatched(request) | RunOutcome::FellBackToCurrent { request, .. } => {
            dispatch_prepared(host, request, false, None, &context);
        }
    }
}

/// Byte range of the editor's current selection, clamped to the buffer. Rune
/// stores `anchor`/`focus` as byte offsets at grapheme boundaries.
fn selected_text(model: &QueryConsoleModel) -> String {
    let editor = &model.editor;
    let start = editor.anchor.min(editor.focus).min(editor.text.len());
    let end = editor.anchor.max(editor.focus).min(editor.text.len());
    editor.text.get(start..end).unwrap_or("").to_owned()
}

/// Run the current editor selection as exactly one validated statement. The
/// selected text is re-split by `query_statement::single_statement` (the same
/// gate a normal Run uses) and dispatched through the controller's `prepare`,
/// so the engine's single-statement check and statement policy still apply: no
/// SQL reaches `dispatch_query` that a normal Run would not. An empty or
/// multi-statement selection falls back to the existing Run (current statement)
/// behavior and its message.
pub fn run_selection<H: QueryConsoleHost>(host: &mut H) {
    host.dismiss_completion();
    let selected = selected_text(host.query_model());
    let Some(sql) = crate::query_statement::single_statement(&selected) else {
        run(host, StatementSelection::Current);
        return;
    };
    let Some(context) = host.query_context() else {
        let model = host.query_model_mut();
        model.error = Some("Choose a connected profile and database first.".into());
        return;
    };
    let row_limit = host.query_model().row_limit;
    match host.query_model_mut().controller.prepare_with_outcome(
        &context,
        &sql,
        0,
        StatementSelection::All,
        row_limit,
    ) {
        RunOutcome::NoStatements => run(host, StatementSelection::Current),
        RunOutcome::AlreadyRunning { .. } => {
            let model = host.query_model_mut();
            model.message = "A query is already running — wait for it or press Cancel.".into();
            model.error = None;
        }
        RunOutcome::Dispatched(request) => {
            dispatch_prepared(host, request, true, None, &context);
        }
        RunOutcome::FellBackToCurrent { request, .. } => {
            dispatch_prepared(
                host,
                request,
                true,
                Some("selection spanned statements; ran the one at the caret"),
                &context,
            );
        }
    }
}

/// Dispatch an EXPLAIN plan request for the single statement under the caret.
/// The Analyze toggle is a request only: the engine refuses ANALYZE for a
/// statement the policy does not classify as a read, whatever the profile mode.
fn run_explain<H: QueryConsoleHost>(host: &mut H) {
    let Some(context) = host.query_context() else {
        let model = host.query_model_mut();
        model.error = Some("Choose a connected profile and database first.".into());
        return;
    };
    let (sql, analyze) = {
        let model = host.query_model();
        let caret_utf16 = caret_utf16(&model.editor);
        let Some(sql) =
            explain_target(&model.editor.text, caret_utf16, StatementSelection::Current)
        else {
            return;
        };
        (sql, model.controller.explain_analyze())
    };
    let model = host.query_model_mut();
    match model.controller.prepare_explain(&context, sql, analyze) {
        PrepareExplain::NoStatement => {}
        PrepareExplain::Dispatch(request) => {
            model.message = if analyze {
                "Analyzing query plan…".into()
            } else {
                "Building query plan…".into()
            };
            model.error = None;
            host.dispatch_explain(request);
        }
    }
}

fn toggle_plan_visible<H: QueryConsoleHost>(host: &mut H) {
    let visible = !host.query_model().controller.explain_visible();
    host.query_model_mut()
        .controller
        .set_explain_visible(visible);
}

/// Stops the running query from the window-level shortcut, whatever control
/// owns focus. The editor's own handler still runs first for its keys.
pub fn stop_running_query(host: &mut impl QueryConsoleHost) {
    stop(host)
}

fn stop<H: QueryConsoleHost>(host: &mut H) {
    let (generation, running, mysql, profile_id) = {
        let model = host.query_model();
        (
            model.controller.generation(),
            matches!(model.controller.state(), QueryConsoleState::Running { .. }),
            model.controller.active_engine() == my_dbms_ffi::ProfileEngine::MySql,
            host.query_context().map(|context| context.profile_id),
        )
    };
    // Hand the pre-cancel generation to the engine before `cancel()` bumps it,
    // so a long-running MySQL query can still be killed on the server.
    if running && mysql {
        if let Some(profile_id) = profile_id {
            let model = host.query_model_mut();
            model.server_cancel_fence_generation = Some(generation);
            model.server_cancel_grace_until =
                Some(crate::browse_refresh_host::monotonic_now() + SERVER_STOP_GRACE);
            host.dispatch_stop_server_query(profile_id, generation);
        }
    }
    let model = host.query_model_mut();
    model.controller.cancel();
    model.active_token = None;
    model.load_more_in_flight = false;
    model.message = "Stop requested; an active database call may finish in the background.".into();
    model.error = None;
    host.stop_query_worker(generation);
}

/// Explicit server-side stop. The token and the existing Cancel path are left
/// untouched: this only asks the host to dispatch the engine-owned KILL QUERY
/// for the profile backing the current run, with a generation for fencing.
fn stop_server<H: QueryConsoleHost>(host: &mut H) {
    let Some(context) = host.query_context() else {
        return;
    };
    let generation = host.query_model().controller.generation();
    host.dispatch_stop_server_query(context.profile_id, generation);
}

/// Request the next page from the run's live Rust continuation. This reuses the
/// host's existing worker dispatch: `execute_request` recognizes the
/// continuation request and never re-runs the user's SQL.
pub(crate) fn load_more<H: QueryConsoleHost>(host: &mut H) {
    let request = {
        let model = host.query_model_mut();
        if !model.has_more || model.load_more_in_flight || model.load_more_unavailable {
            return;
        }
        if matches!(model.controller.state(), QueryConsoleState::Running { .. }) {
            return;
        }
        let Some(request) = model.controller.prepare_load_more() else {
            return;
        };
        model.load_more_in_flight = true;
        request
    };
    host.dispatch_query(request);
}

/// Apply the opt-in formatter to the whole editor as ONE undoable edit.
/// Formatting is never automatic: this is reached only from the toolbar button
/// or the explicit Command-Shift-F chord. An already-formatted draft is left
/// untouched so a no-op Format never pollutes undo history. The caret is kept
/// at the same byte offset (clamped) so the jump is predictable.
pub fn format_editor<H: QueryConsoleHost>(host: &mut H) {
    let original = host.query_model().editor.text.clone();
    let formatted = sql_formatter::format_sql(&original);
    if formatted == original {
        return;
    }
    let editor = host.query_model_mut().editor_edit_mut();
    let caret = editor.focus.min(formatted.len());
    editor.undo_group(|editor| {
        editor.set_selection(0, editor.text.len());
        editor.insert(&formatted);
        editor.set_caret(caret);
    });
}

/// Replace the editor document while keeping the operation as one native undo
/// step. `TextEdit::replace_text` is an app-owned reset and intentionally
/// clears history, so editor commands must use the normal insertion path.
fn replace_editor_text_undoable(model: &mut QueryConsoleModel, text: String, caret: usize) {
    if model.editor.text == text {
        model.editor.set_caret(caret.min(model.editor.text.len()));
        return;
    }
    let editor = model.editor_edit_mut();
    editor.undo_group(|editor| {
        editor.set_selection(0, editor.text.len());
        editor.insert(&text);
        editor.set_caret(caret.min(editor.text.len()));
    });
}

/// The 1-based line a database error points at, from the forms MySQL and D1
/// use ("at line 3", "Line: 3"). Errors without a line keep no jump action.
pub(crate) fn error_line_number(error: &str) -> Option<usize> {
    let lower = error.to_ascii_lowercase();
    for (index, _) in lower.match_indices("line") {
        if lower[..index]
            .chars()
            .next_back()
            .is_some_and(|character| character.is_ascii_alphanumeric())
        {
            continue;
        }
        let after = lower[index + "line".len()..].trim_start();
        let after = after.strip_prefix(':').unwrap_or(after).trim_start();
        let digits: String = after
            .chars()
            .take_while(|character| character.is_ascii_digit())
            .collect();
        if let Some(line) = digits.parse::<usize>().ok().filter(|line| *line > 0) {
            return Some(line);
        }
    }
    None
}

/// Return the byte offset of a 1-based line, including the final empty line
/// after a trailing newline. Invalid or zero line numbers return `None`.
pub(crate) fn line_start_for_number(text: &str, line_number: usize) -> Option<usize> {
    if line_number == 0 {
        return None;
    }
    if line_number == 1 {
        return Some(0);
    }
    text.match_indices('\n')
        .nth(line_number.saturating_sub(2))
        .map(|(index, _)| index + 1)
}

/// Apply the line number field without touching the document's undo history.
/// The field is cleared only after a valid jump, leaving malformed input visible
/// so the user can correct it without losing their place.
pub(crate) fn goto_editor_line<H: QueryConsoleHost>(host: &mut H) {
    let line = host
        .query_model()
        .goto_line
        .text
        .trim()
        .parse::<usize>()
        .ok();
    let Some(line) = line else {
        return;
    };
    let Some(caret) = line_start_for_number(&host.query_model().editor.text, line) else {
        return;
    };
    let model = host.query_model_mut();
    model.editor.set_caret(caret);
    model.editor.focused = true;
    // TextEdit.focused is Rune's state-to-runtime focus request. Clear the
    // transient field's request before asking the editor to win the next
    // focus sync; otherwise two focused inputs leave the winner dependent on
    // tree order rather than on the action the user just submitted.
    model.goto_line.focused = false;
    model.goto_line.replace_text("");
}

fn apply_editor_tool<H: QueryConsoleHost>(host: &mut H, choice: &str) {
    match choice {
        "Go to line (⌃G)" => focus_goto_line(host),
        "Undo (⌘Z)" => host.query_model_mut().editor_edit_mut().undo(),
        "Redo (⇧⌘Z)" => host.query_model_mut().editor_edit_mut().redo(),
        "Comment line (⌘/)" => {
            let (text, caret) = {
                let editor = &host.query_model().editor;
                toggle_sql_comment(&editor.text, editor.focus)
            };
            replace_editor_text_undoable(host.query_model_mut(), text, caret);
        }
        "Duplicate line (⇧⌥↓)" => {
            let (text, caret) = {
                let editor = &host.query_model().editor;
                move_sql_line(&editor.text, editor.focus, false, true)
            };
            replace_editor_text_undoable(host.query_model_mut(), text, caret);
        }
        "Move line up (⌥↑)" | "Move line down (⌥↓)" => {
            let up = choice == "Move line up (⌥↑)";
            let (text, caret) = {
                let editor = &host.query_model().editor;
                move_sql_line(&editor.text, editor.focus, up, false)
            };
            replace_editor_text_undoable(host.query_model_mut(), text, caret);
        }
        _ => {}
    }
}

/// Move keyboard focus to the compact line-number field and select its old
/// value so a shortcut or menu action can be followed by immediate typing.
fn focus_goto_line<H: QueryConsoleHost>(host: &mut H) {
    let model = host.query_model_mut();
    model.editor.focused = false;
    model.goto_line.focused = true;
    model.goto_line.set_selection(0, model.goto_line.text.len());
}

fn line_range_at(text: &str, caret: usize) -> (usize, usize) {
    let caret = caret.min(text.len());
    let start = text[..caret].rfind('\n').map_or(0, |index| index + 1);
    let end = text[caret..]
        .find('\n')
        .map_or(text.len(), |index| caret + index);
    (start, end)
}

/// Copy (and optionally remove) the selection, or the whole line under the
/// caret when nothing is selected. This is the SQL editor's Cmd-C/Cmd-X rule.
pub(crate) fn copy_or_cut_sql(
    text: &str,
    anchor: usize,
    focus: usize,
    cut: bool,
) -> (String, String, usize) {
    let (start, end) = (anchor.min(focus), anchor.max(focus));
    if start < end {
        let copied = text[start..end].to_owned();
        if !cut {
            return (copied, text.to_owned(), focus);
        }
        let mut output = String::with_capacity(text.len());
        output.push_str(&text[..start]);
        output.push_str(&text[end..]);
        let caret = start.min(output.len());
        return (copied, output, caret);
    }

    let caret = focus.min(text.len());
    let (line_start, line_end) = line_range_at(text, caret);
    let copied = text[line_start..line_end].to_owned();
    if !cut {
        return (copied, text.to_owned(), caret);
    }
    let remove_end = if text[line_end..].starts_with('\n') {
        line_end + 1
    } else {
        line_end
    };
    let mut output = String::with_capacity(text.len());
    output.push_str(&text[..line_start]);
    output.push_str(&text[remove_end..]);
    let caret = line_start.min(output.len());
    (copied, output, caret)
}

/// Toggle `--` on the line under the caret, preserving indentation and caret
/// position relative to the line's text.
pub(crate) fn toggle_sql_comment(text: &str, caret: usize) -> (String, usize) {
    let (start, end) = line_range_at(text, caret);
    let line = &text[start..end];
    let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
    let (replacement, caret_shift) = if line[indent_len..].starts_with("--") {
        let remove = if line[indent_len..].starts_with("-- ") {
            3
        } else {
            2
        };
        (
            line[..indent_len].to_owned() + &line[indent_len + remove..],
            -(remove as isize),
        )
    } else {
        (
            format!("{}-- {}", &line[..indent_len], &line[indent_len..]),
            3,
        )
    };
    let mut output = String::with_capacity(text.len() + 4);
    output.push_str(&text[..start]);
    output.push_str(&replacement);
    output.push_str(&text[end..]);
    let shifted = (caret as isize + caret_shift).clamp(start as isize, output.len() as isize);
    (output, shifted as usize)
}

/// Move the line under the caret up/down, or duplicate it in that direction
/// (`Shift+Option+Up/Down`). Out-of-range moves are no-ops.
pub(crate) fn move_sql_line(
    text: &str,
    caret: usize,
    up: bool,
    duplicate: bool,
) -> (String, usize) {
    let caret = caret.min(text.len());
    let source = text[..caret].bytes().filter(|byte| *byte == b'\n').count();
    let line_start = text[..caret].rfind('\n').map_or(0, |index| index + 1);
    let offset = caret - line_start;
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    let target = if up {
        source.checked_sub(1)
    } else if source + 1 < lines.len() {
        Some(source + 1)
    } else {
        None
    };
    let Some(target) = target else {
        return (text.to_owned(), caret);
    };

    if duplicate {
        lines.insert(target, lines[source].clone());
        let prefix: usize = lines.iter().take(target).map(|line| line.len() + 1).sum();
        return (
            lines.join("\n"),
            if up {
                prefix + offset.min(lines[target].len())
            } else {
                caret
            },
        );
    }

    let moving = lines.remove(source);
    lines.insert(target, moving.clone());
    let prefix: usize = lines.iter().take(target).map(|line| line.len() + 1).sum();
    (lines.join("\n"), prefix + offset.min(moving.len()))
}

/// Console-wide chords, shared by the SQL editor and the shell's global key
/// handler so they also work from the results grid and toolbar. Returns true
/// when it consumed `event`. Escape is deliberately not here: the completion
/// popup and higher app layers get it first (see `handle_editor_key`).
pub fn console_chord<H: QueryConsoleHost>(
    host: &mut H,
    event: &rune::KeyEvent,
    _tx: &mut Tx,
) -> bool {
    // Explain gets the Option–Command–Return chord before run chords. Keep it
    // distinct from Command–Return so the run behavior stays unambiguous.
    if event.mods.cmd
        && event.mods.alt
        && !event.mods.shift
        && matches!(&event.key, rune::Key::Enter)
    {
        run_explain(host);
        return true;
    }
    if event.mods.ctrl
        && !event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(&event.key, rune::Key::Text(key) if key.eq_ignore_ascii_case("g"))
    {
        focus_goto_line(host);
        return true;
    }
    // Shift–Command–Return runs the whole file; plain Command–Return runs the
    // selection when there is one, else the statement at the caret. Check the
    // shift chord first: Command–Return also matches it otherwise.
    if event.mods.cmd && event.mods.shift && matches!(&event.key, rune::Key::Enter) {
        run(host, StatementSelection::All);
        return true;
    }
    if event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(&event.key, rune::Key::Enter)
    {
        run_selection(host);
        return true;
    }
    if event.mods.cmd && event.mods.shift && matches!(&event.key, rune::Key::Command('f')) {
        format_editor(host);
        return true;
    }
    if event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(&event.key, rune::Key::Command('.'))
        && matches!(
            host.query_model().controller.state(),
            QueryConsoleState::Running { .. }
        )
    {
        stop(host);
        return true;
    }
    if event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(&event.key, rune::Key::Command('/'))
    {
        let (text, caret) = {
            let editor = &host.query_model().editor;
            toggle_sql_comment(&editor.text, editor.focus)
        };
        replace_editor_text_undoable(host.query_model_mut(), text, caret);
        return true;
    }
    if event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(
            &event.key,
            rune::Key::Command('[') | rune::Key::Command(']')
        )
    {
        let outdent = matches!(&event.key, rune::Key::Command('['));
        let (text, anchor, focus) = {
            let editor = &host.query_model().editor;
            indent_sql(&editor.text, editor.anchor, editor.focus, outdent)
        };
        replace_editor_text_undoable(host.query_model_mut(), text, focus);
        let editor = &mut host.query_model_mut().editor;
        editor.anchor = anchor;
        editor.focus = focus;
        return true;
    }
    false
}

/// Indent every line the selection touches by four spaces, or outdent up to
/// four. Returns the text with the anchor and focus mapped so the selection
/// keeps covering the same characters.
fn indent_sql(text: &str, anchor: usize, focus: usize, outdent: bool) -> (String, usize, usize) {
    let start = anchor.min(focus).min(text.len());
    let end = anchor.max(focus).min(text.len());
    let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
    let line_end = text[end..]
        .find('\n')
        .map_or(text.len(), |index| end + index);
    let lines = text[line_start..line_end].split('\n').collect::<Vec<_>>();
    let mut shifts = Vec::with_capacity(lines.len());
    let mut block = String::with_capacity(line_end - line_start + lines.len() * 4);
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            block.push('\n');
        }
        if outdent {
            let removed = (line.len() - line.trim_start_matches(' ').len()).min(4);
            block.push_str(&line[removed..]);
            shifts.push(-(removed as isize));
        } else {
            block.push_str("    ");
            block.push_str(line);
            shifts.push(4);
        }
    }
    let map = |position: usize| {
        let position = position.clamp(line_start, line_end);
        let mut old = line_start;
        let mut shift = 0isize;
        for (line, delta) in lines.iter().zip(&shifts) {
            if position < old {
                break;
            }
            shift += delta;
            if position <= old + line.len() {
                break;
            }
            old += line.len() + 1;
        }
        (position as isize + shift).max(line_start as isize) as usize
    };
    let mut result = String::with_capacity(text.len() + block.len());
    result.push_str(&text[..line_start]);
    result.push_str(&block);
    result.push_str(&text[line_end..]);
    (result, map(anchor), map(focus))
}

/// Route editor keys before native text editing. Console-wide chords come
/// first; editor-only editing follows; the completion popup gets first refusal
/// on every other key. Escape cancels a running query only when the popup (or
/// another layer) did not consume it, so dismissing suggestions never stops
/// the query behind them.
fn handle_editor_key<H: QueryConsoleHost + CompletionHost>(
    host: &mut H,
    event: &rune::KeyEvent,
    tx: &mut Tx,
) -> bool {
    if console_chord(host, event, tx) {
        return true;
    }
    if event.mods.cmd
        && !event.mods.shift
        && !event.mods.alt
        && matches!(
            &event.key,
            rune::Key::Command('c') | rune::Key::Command('x')
        )
    {
        let cut = matches!(&event.key, rune::Key::Command('x'));
        let model = host.query_model_mut();
        let (copied, text, caret) = copy_or_cut_sql(
            &model.editor.text,
            model.editor.anchor,
            model.editor.focus,
            cut,
        );
        tx.copy(copied);
        if cut {
            replace_editor_text_undoable(model, text, caret);
        }
        return true;
    }
    if event.mods.alt && !event.mods.cmd && matches!(&event.key, rune::Key::Up | rune::Key::Down) {
        let up = matches!(&event.key, rune::Key::Up);
        let (text, caret) = {
            let editor = &host.query_model().editor;
            move_sql_line(&editor.text, editor.focus, up, event.mods.shift)
        };
        replace_editor_text_undoable(host.query_model_mut(), text, caret);
        return true;
    }
    let consumed = handle_key(host, event, tx);
    if !consumed && matches!(&event.key, rune::Key::Escape) {
        // The popup has already had first refusal. Let the host close any
        // higher app-owned layer before Escape is read as "stop the query".
        if host.route_editor_escape(tx) {
            return true;
        }
        if matches!(
            host.query_model().controller.state(),
            QueryConsoleState::Running { .. }
        ) {
            stop(host);
            return true;
        }
    }
    consumed
}

/// Convert Rune's UTF-8 byte caret (its native edit model) to the UTF-16 unit
/// offset used by SQL statement selection and Swift's NSTextView contract.
pub fn caret_utf16(edit: &TextEdit) -> usize {
    edit.text[..edit.focus.min(edit.text.len())]
        .encode_utf16()
        .count()
}

// ---------------------------------------------------------------------------
// Read-only query-results row inspector.
//
// A SQL result has no primary-key identity, so a full value cannot be resolved
// for its rows. This seam projects the bounded preview already held by the
// query grid and never issues a fetch. There are deliberately no edit, delete,
// or full-value read actions: every value here is an owned, in-memory copy.
// ---------------------------------------------------------------------------

/// Shown for bounded previews and in the panel footer. Query rows carry no
/// primary-key identity, so their full values cannot be loaded later.
pub const QUERY_PREVIEW_NOTE: &str = "Preview only — full value unavailable.";

/// One typed field of an inspected query row. Owned bounded-preview values only;
/// no mutator and no path to resolve a full value from the database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryInspectorField {
    pub column_name: String,
    pub data_type: String,
    /// SQL NULL is `None`; a literal `"NULL"` stays `Some("NULL")`.
    pub value: Option<String>,
    /// Presentation text (timestamp rewrite and truncation marker applied).
    pub rendered_value: Option<String>,
    pub truncated: bool,
    pub is_primary_key: bool,
    pub value_style: InspectorValueStyle,
    pub mode_label: Option<String>,
    pub secondary_text: Option<String>,
    pub caption: Option<String>,
}

impl QueryInspectorField {
    /// Text copied by the read-only field button. JSON values are compacted to
    /// the same canonical bytes Swift pastes via `compactJSONForSave`; every
    /// other bounded value is copied verbatim. No full-value FFI read happens
    /// here. SQL NULL is copied as the text `"NULL"`.
    pub fn copy_value(&self) -> String {
        let raw = self.value.as_deref().unwrap_or("NULL");
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(parsed) => serde_json::to_string(&parsed).unwrap_or_else(|_| raw.to_owned()),
            Err(_) => raw.to_owned(),
        }
    }
}

/// Immutable projection of one row from the query grid's bounded page. The
/// captured context identity lets a host reject the model after the result,
/// schema, or row identity changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryInspectorModel {
    pub row_index: usize,
    pub row_identity: String,
    /// Generation-scoped identity of the query result that produced this row.
    pub table_key: String,
    pub schema_generation: Option<u64>,
    pub fields: Vec<QueryInspectorField>,
}

impl QueryInspectorModel {
    pub fn row_number(&self) -> usize {
        self.row_index.saturating_add(1)
    }
}

/// Project a bounded query row into a read-only model. Returns `None` for an
/// out-of-range index. Only in-memory projection happens here.
pub fn capture_query_inspector(grid: &GridState, row_index: usize) -> Option<QueryInspectorModel> {
    let row = crate::grid::inspector::inspect_row(grid, row_index)?;
    let fields = row
        .cells
        .into_iter()
        .map(|cell| QueryInspectorField {
            column_name: cell.column_name,
            data_type: cell.data_type,
            value: cell.value,
            rendered_value: cell.rendered_value,
            truncated: cell.truncated,
            is_primary_key: cell.is_primary_key,
            value_style: cell.value_style,
            mode_label: cell.mode_label,
            secondary_text: cell.secondary_text,
            caption: cell.cached_caption,
        })
        .collect();
    Some(QueryInspectorModel {
        row_index,
        row_identity: row.row_identity,
        table_key: grid.table_key().to_owned(),
        schema_generation: grid.schema_generation(),
        fields,
    })
}

/// False once the inspected row no longer belongs to the current query result.
pub fn query_inspector_is_current(model: &QueryInspectorModel, grid: &GridState) -> bool {
    model.table_key == grid.table_key()
        && model.schema_generation == grid.schema_generation()
        && grid.row_identity_at(model.row_index) == Some(model.row_identity.as_str())
}

/// Host seam. The host keeps one optional model and filter text, and exposes
/// the same bounded grid that holds SQL results.
pub trait QueryInspectorHost: 'static {
    fn query_inspector(&self) -> Option<&QueryInspectorModel>;
    fn query_inspector_mut(&mut self) -> &mut Option<QueryInspectorModel>;
    fn query_inspector_filter(&self) -> &TextEdit;
    fn query_inspector_filter_mut(&mut self) -> &mut TextEdit;
    fn query_inspector_grid(&self) -> &GridState;
}

/// Callback signature accepted by `grid::build_with_header_menu_layer`'s
/// `on_inspect` slot. Pass `Some(inspect_query_row::<YourHost>)`.
pub type QueryOnInspect<S> = fn(&mut S, usize, &mut Tx);

/// Host hook bound as the query grid's `on_inspect`. Captures the bounded row
/// only; it never mutates the grid or fetches inside the event callback.
pub fn inspect_query_row<H: QueryInspectorHost>(host: &mut H, row: usize, _tx: &mut Tx) {
    *host.query_inspector_mut() = capture_query_inspector(host.query_inspector_grid(), row);
}

/// Step within the same bounded result. Stale or other-context models are
/// ignored instead of walking a different page.
pub fn step_query_inspector<H: QueryInspectorHost>(host: &mut H, delta: isize) {
    let Some(current) = host.query_inspector().cloned() else {
        return;
    };
    let grid = host.query_inspector_grid();
    if !query_inspector_is_current(&current, grid) {
        return;
    }
    let target = current
        .row_index
        .saturating_add_signed(delta)
        .min(grid.row_count().saturating_sub(1));
    *host.query_inspector_mut() = capture_query_inspector(grid, target);
}

pub fn close_query_inspector<H: QueryInspectorHost>(host: &mut H) {
    *host.query_inspector_mut() = None;
}

/// Render the read-only panel. Hidden when nothing is open or the owning query
/// result is no longer current, so stale values are never displayed.
pub fn query_inspector_view<H: QueryInspectorHost>(host: &H, kit: &Kit) -> El {
    let Some(model) = host.query_inspector() else {
        return el().key("query-inspector-hidden").h(0.0);
    };
    if !query_inspector_is_current(model, host.query_inspector_grid()) {
        return el().key("query-inspector-stale").h(0.0);
    }
    let row_index = model.row_index;
    let has_previous = row_index > 0;
    let has_next = row_index.saturating_add(1) < host.query_inspector_grid().row_count();
    let t = &kit.c;
    let mut panel = col()
        .key("query-inspector")
        .w(300.0)
        .min_w(220.0)
        .h_full()
        .min_h(0.0)
        .fill(t.bg_base)
        .gap(4.0);
    panel = panel.child(
        row()
            .key("query-inspector-header")
            .w_full()
            .center_y()
            .gap(4.0)
            .px(12.0)
            .py(8.0)
            .child(
                col().grow(1.0).min_w(0.0).child(
                    text(format!("Row {}", model.row_number()))
                        .font(TextStyle::new(13.0, 620.0))
                        .color(t.text_base),
                ),
            )
            .child(
                Button::new("Previous")
                    .variant(ButtonVariant::Ghost)
                    .control_size(rune_kit::ControlSize::Small)
                    .disabled(!has_previous)
                    .on_press(|host: &mut H| step_query_inspector(host, -1))
                    .build(kit)
                    .key("query-inspector-previous"),
            )
            .child(
                Button::new("Next")
                    .variant(ButtonVariant::Ghost)
                    .control_size(rune_kit::ControlSize::Small)
                    .disabled(!has_next)
                    .on_press(|host: &mut H| step_query_inspector(host, 1))
                    .build(kit)
                    .key("query-inspector-next"),
            )
            .child(
                Button::new("Close")
                    .variant(ButtonVariant::Ghost)
                    .control_size(rune_kit::ControlSize::Small)
                    .on_press(close_query_inspector::<H>)
                    .build(kit)
                    .key("query-inspector-close"),
            ),
    );

    let filter = TextInput::new(host.query_inspector_filter())
        .placeholder("Filter columns")
        .label("Filter query result fields")
        .width(None)
        .on_edit(|host: &mut H| host.query_inspector_filter_mut())
        .build(kit)
        .key("query-inspector-filter");
    panel = panel.child(row().w_full().px(12.0).py(7.0).child(filter));
    panel = panel.child(el().h(1.0).w_full().fill(t.border_muted));

    let needle = host.query_inspector_filter().text.trim().to_lowercase();
    let visible_total = model
        .fields
        .iter()
        .filter(|field| needle.is_empty() || field.column_name.to_lowercase().contains(&needle))
        .count();
    let mut fields = col()
        .key("query-inspector-fields")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    let mut visible = 0usize;
    for (column, field) in model.fields.iter().enumerate() {
        if !needle.is_empty() && !field.column_name.to_lowercase().contains(&needle) {
            continue;
        }
        visible += 1;
        let value = field.rendered_value.clone().unwrap_or_else(|| {
            if field.value.is_none() {
                "NULL".to_owned()
            } else {
                field.copy_value()
            }
        });
        let value_color = if field.value.is_none() {
            t.text_muted
        } else if field.value_style == InspectorValueStyle::BooleanTrue {
            t.success.fg
        } else if field.value_style == InspectorValueStyle::BooleanFalse {
            t.danger.fg
        } else {
            t.text_base
        };
        let copy_value = field.copy_value();
        let mut field_el = col()
            .key(format!("query-inspector-field-{column}"))
            .w_full()
            .gap(3.0)
            .px(12.0)
            .py(7.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(4.0)
                    .child(
                        col().grow(1.0).min_w(0.0).child(
                            text(field.column_name.clone())
                                .font(TextStyle::new(12.0, 600.0).mono())
                                .color(t.text_base)
                                .wrap()
                                .wrap_anywhere(),
                        ),
                    )
                    .child(
                        Button::new("Copy")
                            .variant(ButtonVariant::Ghost)
                            .help("Copy the bounded preview value")
                            .on_press_tx(move |_: &mut H, tx: &mut Tx| tx.copy(copy_value.clone()))
                            .build(kit)
                            .key(format!("query-inspector-copy-{column}")),
                    ),
            )
            .child(
                text(value)
                    .font(crate::theme::text::body().mono())
                    .color(value_color)
                    .w_full()
                    .wrap()
                    .wrap_anywhere(),
            );
        if let Some(secondary) = field.secondary_text.as_deref() {
            field_el = field_el.child(
                text(format!("DB · {secondary}"))
                    .font(crate::theme::text::mono())
                    .color(t.text_muted)
                    .wrap()
                    .wrap_anywhere(),
            );
        }
        if let Some(caption) = field.caption.as_deref() {
            field_el = field_el.child(
                text(caption)
                    .font(crate::theme::text::small())
                    .color(t.text_muted),
            );
        }
        if field.truncated {
            field_el = field_el.child(
                text(QUERY_PREVIEW_NOTE)
                    .key(format!("query-inspector-preview-note-{column}"))
                    .font(crate::theme::text::small())
                    .color(t.warning.fg)
                    .wrap(),
            );
        }
        fields = fields.child(field_el);
        if visible < visible_total {
            fields = fields.child(el().h(1.0).w_full().fill(t.border_muted));
        }
    }
    if visible == 0 {
        fields = fields.child(
            text("No columns match")
                .font(crate::theme::text::body())
                .color(t.text_muted),
        );
    }
    panel = panel.child(fields);
    panel.child(
        row()
            .key("query-inspector-footer")
            .w_full()
            .padding(8.0)
            .child(
                text(QUERY_PREVIEW_NOTE)
                    .font(TextStyle::new(10.0, 430.0))
                    .color(t.text_faint)
                    .wrap(),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::prepare_page_with_timestamps;
    use crate::settings::TimestampDisplayMode;
    use my_dbms_ffi::{
        ColumnChunk, ColumnKind, ExplainPlan, ProfileAccessMode, TableColumnRecord, TablePageRecord,
    };
    use rune::{Env, Ime, Runtime};

    #[test]
    fn query_header_actions_allow_page_sort_and_clear_but_not_database_sort() {
        assert!(query_sort_scope_allows(HeaderSortScope::CurrentPage));
        assert!(query_sort_scope_allows(HeaderSortScope::Clear));
        assert!(!query_sort_scope_allows(HeaderSortScope::Database));
    }

    #[test]
    fn query_sort_label_marks_the_scope_as_page_local() {
        let ascending = my_dbms_ffi::TableSortInput {
            column: "email".into(),
            direction: my_dbms_ffi::TableSortDirection::Ascending,
        };
        let descending = my_dbms_ffi::TableSortInput {
            column: "email".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        };
        assert_eq!(
            query_sort_label(Some(&ascending)).as_deref(),
            Some(" · ↑ email (page)")
        );
        assert_eq!(
            query_sort_label(Some(&descending)).as_deref(),
            Some(" · ↓ email (page)")
        );
        assert_eq!(query_sort_label(None), None);
    }

    /// The row count moved to the results footer (DX-18), so the status line
    /// only pluralizes the statement count and flags a truncated result.
    #[test]
    fn completion_message_pluralizes_statements_and_flags_more_available() {
        assert_eq!(completion_message(1, false), "1 statement complete");
        assert_eq!(
            completion_message(1, true),
            "1 statement complete · more available"
        );
        assert_eq!(completion_message(2, false), "2 statements complete");
        assert_eq!(completion_message(0, false), "0 statements complete");
    }

    #[test]
    fn caret_uses_live_editor_focus_and_converts_astral_characters_to_utf16() {
        let mut edit = TextEdit::new("SELECT '😀'; SELECT 2");
        edit.set_caret("SELECT '😀';".len());
        assert_eq!(caret_utf16(&edit), "SELECT '😀';".encode_utf16().count());
    }

    #[derive(Default)]
    struct FormatHost {
        model: QueryConsoleModel,
    }

    impl QueryConsoleHost for FormatHost {
        fn query_model(&self) -> &QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<QueryContext> {
            None
        }
        fn dispatch_query(&mut self, _: QueryExecutionRequest) {}
        fn stop_query_worker(&mut self, _: u64) {}
        fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
    }

    impl CompletionHost for FormatHost {
        fn completion_state(&self) -> &CompletionState {
            &self.model.completion
        }
        fn completion_state_mut(&mut self) -> &mut CompletionState {
            &mut self.model.completion
        }
        fn completion_snapshot(
            &self,
        ) -> Option<crate::query::query_completion::CompletionSnapshot> {
            None
        }
        fn dispatch_completion(&mut self, _: crate::query::QueryCompletionRequest) {}
    }

    #[test]
    fn format_editor_is_one_undoable_edit() {
        let mut host = FormatHost::default();
        host.model.editor = TextEdit::new("select a from t where x = 1");
        host.model.editor.set_caret(9);

        format_editor(&mut host);
        assert_eq!(host.model.editor.text, "SELECT a\nFROM t\nWHERE x = 1");

        host.model.editor.undo();
        assert_eq!(
            host.model.editor.text, "select a from t where x = 1",
            "one undo must restore the whole original draft"
        );
        host.model.editor.redo();
        assert_eq!(
            host.model.editor.text, "SELECT a\nFROM t\nWHERE x = 1",
            "one redo must restore the whole formatted draft"
        );
    }

    #[test]
    fn formatting_is_opt_in_only() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = FormatHost::default();
        host.model.editor = TextEdit::new("select a from t");

        // Rendering and ordinary/unrelated keys never format the draft.
        let mut tx = Tx::default();
        assert!(!handle_editor_key(
            &mut host,
            &KeyEvent::from(Key::Text("x".into())),
            &mut tx
        ));
        assert!(!handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Command('f'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.model.editor.text, "select a from t");

        // Only the explicit Command-Shift-F chord formats.
        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Command('f'),
                mods: Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.model.editor.text, "SELECT a\nFROM t");
    }

    #[test]
    fn format_editor_noop_does_not_create_undo_history() {
        let mut host = FormatHost::default();
        host.model.editor = TextEdit::new("SELECT a\nFROM t");
        format_editor(&mut host);
        assert_eq!(host.model.editor.text, "SELECT a\nFROM t");
        host.model.editor.undo();
        assert_eq!(
            host.model.editor.text, "SELECT a\nFROM t",
            "a no-op Format must not enter undo history"
        );
    }

    #[test]
    fn completion_placement_uses_caret_window_rect_and_clamps_to_viewport() {
        let placement = completion_placement(
            [315.0, 175.0, 1.0, 20.0],
            [100.0, 80.0, 400.0, 240.0],
            [112.0, 100.0, 376.0, 200.0],
            360.0,
            148.0,
        );
        assert_eq!(
            placement,
            CompletionPlacement {
                x: 28.0,
                y: 115.0,
                width: 360.0,
                height: 105.0
            }
        );

        let narrow = completion_placement(
            [270.0, 260.0, 1.0, 20.0],
            [100.0, 100.0, 220.0, 180.0],
            [110.0, 110.0, 200.0, 160.0],
            360.0,
            148.0,
        );
        assert_eq!(narrow.width, 200.0);
        assert!(narrow.x >= 10.0 && narrow.x + narrow.width <= 210.0);
        assert!(narrow.y >= 10.0 && narrow.y + narrow.height <= 170.0);
        assert!(
            narrow.y < 160.0,
            "popup flips above a caret near the bottom: {narrow:?}"
        );
    }

    #[derive(Default)]
    struct CompletionRuntime {
        editor: TextEdit,
    }

    fn completion_runtime_view(state: &CompletionRuntime, cx: &mut Cx<CompletionRuntime>) -> El {
        let mut root = col().key("frame").w_full().h_full().padding(2.0).child(
            col()
                .key("viewport")
                .w_full()
                .h_full()
                .padding(12.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    rune::text_input(&state.editor, TextStyle::new(13.0, 450.0).mono().lh(20.0))
                        .key("sql-editor")
                        .w_full()
                        .spans(sql_highlighter::spans(&state.editor.text, true))
                        .on_edit(|s: &mut CompletionRuntime| &mut s.editor),
                ),
        );
        if let (Some(caret), Some(frame), Some(viewport)) = (
            cx.caret("sql-editor"),
            cx.window_layout("frame"),
            cx.window_layout("viewport"),
        ) {
            let p = completion_placement(caret, frame, viewport, 180.0, 80.0);
            root = root.child(
                rune::el()
                    .key("popup")
                    .absolute(p.x, p.y)
                    .size(p.width, p.height),
            );
        }
        root
    }

    fn runtime_element(rt: &Runtime<CompletionRuntime>, key: &str) -> rune::runtime::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
    }

    fn assert_runtime_popup_inside_viewport(rt: &Runtime<CompletionRuntime>, what: &str) {
        let popup = runtime_element(rt, "popup").rect;
        let viewport = runtime_element(rt, "viewport").rect;
        assert!(
            popup[0] >= viewport[0] - 0.01 && popup[1] >= viewport[1] - 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
        assert!(
            popup[0] + popup[2] <= viewport[0] + viewport[2] + 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
        assert!(
            popup[1] + popup[3] <= viewport[1] + viewport[3] + 0.01,
            "{what}: {popup:?} vs {viewport:?}"
        );
    }

    #[test]
    fn runtime_completion_follows_soft_wrapping_and_later_scrolled_lines() {
        let mut editor = TextEdit::new("SELECT ".to_owned() + &"column_name, ".repeat(12));
        editor.set_caret(30);
        editor.focused = true;
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (280.0, 190.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let first = runtime_element(&rt, "sql-editor").caret.unwrap();
        rt.update(|s, _| s.editor.set_caret(s.editor.text.len()));
        rt.frame(1.0 / 60.0);
        let wrapped = runtime_element(&rt, "sql-editor").caret.unwrap();
        assert!(
            wrapped[1] > first[1] + 20.0,
            "caret follows a soft-wrapped long line: {first:?} -> {wrapped:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "soft wrap");

        rt.ime(Ime::Commit(
            (1..=18)
                .map(|n| format!("\nSELECT {n}"))
                .collect::<String>(),
        ));
        rt.frame(1.0 / 60.0);
        let later = runtime_element(&rt, "sql-editor").caret.unwrap();
        let editor_rect = runtime_element(&rt, "sql-editor").rect;
        assert!(
            editor_rect[1] < runtime_element(&rt, "viewport").rect[1] - 20.0,
            "later line is reached by scrolling: {editor_rect:?}"
        );
        assert!(
            later[1] >= runtime_element(&rt, "viewport").rect[1] - 0.01,
            "caret uses its scrolled window position: {later:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "scrolled later line");
    }

    #[test]
    fn runtime_completion_tracks_non_ascii_ime_caret_and_narrow_bounds() {
        let mut editor = TextEdit::new("SELECT ".to_owned() + &"x".repeat(70));
        editor.focused = true;
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (220.0, 130.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        rt.ime(Ime::Preedit("あ😀い".into(), Some((3, 3)), Vec::new()));
        rt.frame(1.0 / 60.0);
        let mid = runtime_element(&rt, "sql-editor").caret.unwrap();
        rt.ime(Ime::Preedit("あ😀い".into(), Some((9, 9)), Vec::new()));
        rt.frame(1.0 / 60.0);
        let end = runtime_element(&rt, "sql-editor").caret.unwrap();
        assert!(
            end[0] > mid[0] + 1.0 || end[1] > mid[1],
            "IME caret follows composed graphemes: {mid:?} -> {end:?}"
        );
        assert_runtime_popup_inside_viewport(&rt, "narrow IME composition");
    }

    #[test]
    fn highlighted_runtime_editor_keeps_typing_selection_undo_and_ime() {
        use rune::{Key, KeyEvent, Mods};

        let mut editor = TextEdit::new("SELECT name");
        editor.focused = true;
        editor.set_selection(7, 11);
        let mut rt = Runtime::new(
            CompletionRuntime { editor },
            completion_runtime_view,
            (320.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        rt.key(KeyEvent {
            key: Key::Text("x".into()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
        rt.update(|state, _| assert_eq!(state.editor.text, "SELECT x"));

        rt.key(KeyEvent {
            key: Key::Command('z'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        });
        rt.frame(2.0 / 60.0);
        rt.update(|state, _| {
            assert_eq!(state.editor.text, "SELECT name");
            assert_eq!((state.editor.anchor, state.editor.focus), (7, 11));
        });

        rt.ime(rune::Ime::Preedit("値".into(), Some((0, 3)), Vec::new()));
        rt.frame(3.0 / 60.0);
        rt.ime(rune::Ime::Commit("値".into()));
        rt.frame(4.0 / 60.0);
        rt.update(|state, _| assert_eq!(state.editor.text, "SELECT 値"));
    }

    #[derive(Default)]
    struct QueryRunHost {
        model: QueryConsoleModel,
        context: Option<QueryContext>,
        dispatched: Vec<QueryExecutionRequest>,
        explain_dispatched: Vec<crate::query::ExplainExecutionRequest>,
        installed: Vec<TablePageRecord>,
        installed_as_continuation: Vec<bool>,
        cleared: usize,
        history: QueryHistory,
        history_open: bool,
        saved: Vec<SnippetDraft>,
        save_error: Option<String>,
    }

    impl QueryConsoleHost for QueryRunHost {
        fn query_model(&self) -> &QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<QueryContext> {
            self.context.clone()
        }
        fn dispatch_query(&mut self, request: QueryExecutionRequest) {
            self.dispatched.push(request);
        }
        fn dispatch_explain(&mut self, request: crate::query::ExplainExecutionRequest) {
            self.explain_dispatched.push(request);
        }
        fn stop_query_worker(&mut self, _generation: u64) {}
        fn install_query_page(&mut self, page: TablePageRecord) {
            self.installed_as_continuation
                .push(self.model.installing_continuation_page);
            self.installed.push(page);
        }
        fn clear_query_result(&mut self) {
            self.cleared += 1;
        }
        fn record_query_history(&mut self, entry: HistoryEntry) {
            self.history.record(entry);
        }
        fn query_history(&self) -> Option<&QueryHistory> {
            Some(&self.history)
        }
        fn query_history_open(&self) -> bool {
            self.history_open
        }
        fn set_query_history_open(&mut self, open: bool) {
            self.history_open = open;
        }
        fn save_snippet(&mut self, draft: SnippetDraft) -> Result<(), String> {
            if let Some(error) = &self.save_error {
                return Err(error.clone());
            }
            self.saved.push(draft);
            Ok(())
        }
        fn dismiss_completion(&mut self) {
            crate::query::query_completion::dismiss_completion(self);
        }
    }

    impl CompletionHost for QueryRunHost {
        fn completion_state(&self) -> &CompletionState {
            &self.model.completion
        }
        fn completion_state_mut(&mut self) -> &mut CompletionState {
            &mut self.model.completion
        }
        fn completion_snapshot(
            &self,
        ) -> Option<crate::query::query_completion::CompletionSnapshot> {
            None
        }
        fn dispatch_completion(&mut self, _: crate::query::QueryCompletionRequest) {}
    }

    #[test]
    fn explain_cache_refreshes_only_when_the_editor_changes() {
        let mut model = QueryConsoleModel::default();
        assert_eq!(model.explain_cache.borrow().revision, None);

        model.editor = TextEdit::new("SELECT 1");
        model.refresh_explain_cache();
        let first = model.explain_cache.borrow().clone();
        assert_eq!(first.sql.as_deref(), Some("SELECT 1"));

        model.refresh_explain_cache();
        assert_eq!(model.explain_cache.borrow().revision, first.revision);

        model.editor.set_caret(0);
        model.refresh_explain_cache();
        assert_ne!(model.explain_cache.borrow().revision, first.revision);

        model.editor = TextEdit::new("DELETE FROM t");
        model.refresh_explain_cache();
        let changed = model.explain_cache.borrow().clone();
        assert_ne!(changed.revision, first.revision);
        assert_eq!(changed.sql.as_deref(), Some("DELETE FROM t"));
    }

    #[test]
    fn default_row_limit_matches_swift_console() {
        assert_eq!(QueryConsoleModel::default().row_limit, 200);
    }

    #[test]
    fn idle_prompt_hides_for_running_error_and_completion_messages() {
        let mut model = QueryConsoleModel::default();
        assert_eq!(model.message, IDLE_PROMPT);
        assert!(idle_prompt(&model, false));
        assert!(!idle_prompt(&model, true));
        model.error = Some("boom".into());
        assert!(!idle_prompt(&model, false));
        model.error = None;
        model.message = "Running query…".into();
        assert!(!idle_prompt(&model, false));
    }

    #[test]
    fn submitting_a_query_remembers_it_for_the_previous_run_hint() {
        let context = QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture-db".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let mut host = QueryRunHost {
            model: QueryConsoleModel::default(),
            context: Some(context),
            dispatched: Vec::new(),
            installed: Vec::new(),
            ..QueryRunHost::default()
        };

        assert_eq!(previous_run_hint(&host.model), None);

        let source = "SELECT 1;\nSELECT 2;";
        host.model.editor = TextEdit::new(source);
        run(&mut host, StatementSelection::Current);
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(
            host.model.last_run_sql,
            host.dispatched[0].statements.join("\n")
        );
        assert_eq!(host.model.message, "Running query…");
        assert_eq!(previous_run_hint(&host.model), None);

        // A second Run is guarded while the first is in flight. Settle it
        // through the normal completion path before starting the next one.
        let generation = host.dispatched[0].generation;
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(1, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );

        host.model.editor = TextEdit::new("");
        assert_eq!(previous_run_hint(&host.model), Some("previous run"));

        host.model.editor = TextEdit::new(source);
        run(&mut host, StatementSelection::All);
        assert_eq!(host.dispatched.len(), 2);
        assert_eq!(
            host.model.last_run_sql, "SELECT 1\nSELECT 2",
            "Copy SQL must be the exact bytes sent, not the raw editor source"
        );
        assert_eq!(host.model.last_run_sql, host.dispatched[1].sent_sql());
        host.model.editor = TextEdit::new("");
        assert_eq!(previous_run_hint(&host.model), Some("previous run"));
    }

    #[test]
    fn copy_sql_is_byte_identical_to_dispatched_multi_space_multi_statement_sql() {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        let source = "  SELECT  1 ; \n\n  SELECT   2  ;  -- trailing comment  ";
        host.model.editor = TextEdit::new(source);

        run(&mut host, StatementSelection::All);
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(host.dispatched[0].statements, ["SELECT  1", "SELECT   2"]);
        assert_eq!(host.model.last_run_sql, "SELECT  1\nSELECT   2");
        assert_eq!(host.model.last_run_sql, host.dispatched[0].sent_sql());
        assert_ne!(host.model.last_run_sql, source);

        let first_generation = host.dispatched[0].generation;
        query_completed(
            &mut host,
            first_generation,
            Ok(QueryRunResult {
                page: result_page(1, false),
                statements_completed: 2,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );

        let selection_source = "  SELECT   7 ; SELECT   8; ";
        host.model.editor = TextEdit::new(selection_source);
        host.model.editor.set_selection(2, 12);
        run_selection(&mut host);
        assert_eq!(host.dispatched.len(), 2);
        assert_eq!(host.dispatched[1].statements, ["SELECT   7"]);
        assert_eq!(host.model.last_run_sql, host.dispatched[1].sent_sql());
        assert_eq!(host.model.last_run_sql, "SELECT   7");
    }

    #[test]
    fn a_second_run_while_running_is_guarded_with_an_honest_message() {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        assert_eq!(host.dispatched.len(), 1);

        run(&mut host, StatementSelection::Current);
        assert_eq!(
            host.dispatched.len(),
            1,
            "a duplicate Cmd+Enter must not supersede the first run"
        );
        assert_eq!(
            host.model.message,
            "A query is already running — wait for it or press Cancel."
        );
        assert!(host.model.error.is_none());
    }

    #[test]
    fn starting_a_run_dismisses_and_fences_the_completion_popup() {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        host.model.completion.visible = true;
        host.model.completion.items = vec![my_dbms_ffi::SqlCompletionRecord {
            kind: my_dbms_ffi::SqlCompletionKind::Keyword,
            label: "SELECT".into(),
            detail: "keyword".into(),
        }];
        let generation = host.model.completion.current_generation();

        run(&mut host, StatementSelection::Current);

        assert!(!host.model.completion.visible, "popup closes on run");
        assert_ne!(
            generation,
            host.model.completion.current_generation(),
            "a late completion response must be fenced"
        );
    }

    fn selection_context() -> QueryContext {
        QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture-db".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        }
    }

    fn host_with_selection(source: &str, needle: &str) -> QueryRunHost {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new(source);
        let start = source.find(needle).unwrap();
        host.model.editor.set_selection(start, start + needle.len());
        host
    }

    #[test]
    fn run_selection_dispatches_only_the_validated_selected_statement() {
        let source = "SELECT 1;\nSELECT 2;\nUPDATE t SET x = 1;";
        let mut host = host_with_selection(source, "SELECT 2");
        run_selection(&mut host);
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(host.dispatched[0].statements, ["SELECT 2"]);
        assert_eq!(host.model.last_run_sql, "SELECT 2");
        assert_eq!(host.model.message, "Running query…");
        assert!(host.model.active_token.is_some());
        assert_eq!(source, "SELECT 1;\nSELECT 2;\nUPDATE t SET x = 1;");
    }

    #[test]
    fn selection_run_marks_the_result_and_a_normal_run_clears_it() {
        let mut host = host_with_selection("SELECT 1;\nSELECT 2;", "SELECT 2");
        run_selection(&mut host);
        assert!(host.model.last_run_from_selection);

        let mut normal = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        normal.model.editor = TextEdit::new("SELECT 1;");
        normal.model.last_run_from_selection = true;
        run(&mut normal, StatementSelection::Current);
        assert_eq!(normal.dispatched.len(), 1);
        assert!(!normal.model.last_run_from_selection);
    }

    #[test]
    fn run_selection_rejects_multi_statement_and_empty_selections_by_falling_back() {
        for (source, needle) in [
            ("SELECT 1; SELECT 2;\nSELECT 3;", "SELECT 1; SELECT 2;"),
            ("SELECT 1;\nSELECT 2;", ""),
        ] {
            let mut actual = host_with_selection(source, needle);
            let mut expected = QueryRunHost {
                context: Some(selection_context()),
                ..QueryRunHost::default()
            };
            expected.model.editor = actual.model.editor.clone();

            run_selection(&mut actual);
            run(&mut expected, StatementSelection::Current);

            assert_eq!(
                actual.dispatched.len(),
                1,
                "fallback dispatches exactly once"
            );
            assert_eq!(
                actual.dispatched[0].statements, expected.dispatched[0].statements,
                "invalid selection must fall back to the existing Run behavior"
            );
            assert_eq!(actual.dispatched[0].statements.len(), 1);
        }
    }

    #[test]
    fn run_selection_without_a_context_reports_the_existing_error() {
        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1");
        host.model.editor.set_selection(0, 8);
        run_selection(&mut host);
        assert!(host.dispatched.is_empty());
        assert_eq!(
            host.model.error.as_deref(),
            Some("Choose a connected profile and database first.")
        );
    }

    #[test]
    fn return_chords_run_selection_else_statement_and_shift_runs_the_file() {
        use rune::{Key, KeyEvent, Mods};

        let source = "SELECT 1;\nSELECT 2;";
        let mut tx = Tx::default();
        let cmd = || KeyEvent {
            key: Key::Enter,
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        };
        let cmd_shift = || KeyEvent {
            key: Key::Enter,
            mods: Mods {
                cmd: true,
                shift: true,
                ..Mods::default()
            },
        };

        let mut selection_host = host_with_selection(source, "SELECT 2");
        assert!(handle_editor_key(&mut selection_host, &cmd(), &mut tx));
        assert_eq!(selection_host.dispatched[0].statements, ["SELECT 2"]);

        // With no selection the plain chord runs the statement at the caret.
        let mut current_host = host_with_selection(source, "SELECT 2");
        current_host.model.editor.set_caret(0);
        assert!(handle_editor_key(&mut current_host, &cmd(), &mut tx));
        assert_eq!(current_host.dispatched[0].statements, ["SELECT 1"]);

        // Shift–Command–Return runs the whole file.
        let mut file_host = host_with_selection(source, "SELECT 2");
        assert!(handle_editor_key(&mut file_host, &cmd_shift(), &mut tx));
        assert_eq!(file_host.dispatched[0].statements, ["SELECT 1", "SELECT 2"]);
    }

    #[test]
    fn comment_and_indent_chords_edit_the_editor_text() {
        use rune::{Key, KeyEvent, Mods};

        let mut tx = Tx::default();
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        host.model.editor.set_caret(0);
        let chord = |key| KeyEvent {
            key: Key::Command(key),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        };

        assert!(handle_editor_key(&mut host, &chord('/'), &mut tx));
        assert_eq!(host.model.editor.text, "-- SELECT 1;\nSELECT 2;");
        assert!(handle_editor_key(&mut host, &chord('/'), &mut tx));
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");

        host.model.editor.set_caret(0);
        assert!(handle_editor_key(&mut host, &chord(']'), &mut tx));
        assert_eq!(host.model.editor.text, "    SELECT 1;\nSELECT 2;");
        assert_eq!(host.model.editor.focus, 4, "the caret follows the indent");
        assert!(handle_editor_key(&mut host, &chord('['), &mut tx));
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");
        assert_eq!(host.model.editor.focus, 0, "outdent clamps at column zero");

        // A selection indents every line it touches.
        host.model.editor.set_selection(0, 10);
        assert!(handle_editor_key(&mut host, &chord(']'), &mut tx));
        assert_eq!(host.model.editor.text, "    SELECT 1;\n    SELECT 2;");
    }

    #[test]
    fn explain_chord_dispatches_the_current_statement_without_running_it() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = host_with_selection("SELECT 1;\nSELECT 2;", "SELECT 2");
        host.model.editor.set_caret(0);
        let mut tx = Tx::default();
        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Enter,
                mods: Mods {
                    cmd: true,
                    alt: true,
                    ..Mods::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.explain_dispatched.len(), 1);
        assert_eq!(host.explain_dispatched[0].sql, "SELECT 1");
        assert!(host.dispatched.is_empty(), "Explain must not run SQL");
    }

    #[test]
    fn control_g_focuses_and_selects_the_go_to_line_field() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1");
        host.model.editor.focused = true;
        host.model.goto_line = TextEdit::new("12");
        let mut tx = Tx::default();
        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Text("g".into()),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            },
            &mut tx
        ));
        assert!(!host.model.editor.focused);
        assert!(host.model.goto_line.focused);
        assert_eq!(
            (host.model.goto_line.anchor, host.model.goto_line.focus),
            (0, 2)
        );
    }

    #[test]
    fn current_run_uses_the_actual_editor_caret_and_preserves_the_buffer() {
        let source = "SELECT '😀';\nSELECT 2;";
        let mut editor = TextEdit::new(source);
        editor.set_caret(source.find("SELECT 2").unwrap());
        let before = editor.text.clone();
        let context = QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture-db".into(),
            access_mode: ProfileAccessMode::ReadWrite,
        };
        let mut controller = QueryConsoleController::new();
        let request = match controller.prepare(
            &context,
            &editor.text,
            caret_utf16(&editor),
            StatementSelection::Current,
            50,
        ) {
            PrepareQuery::Dispatch(request) => request,
            PrepareQuery::NoStatements => panic!("expected a current statement"),
        };
        assert_eq!(request.statements, ["SELECT 2"]);
        assert_eq!(request.row_limit, 50);
        assert_eq!(editor.text, before);
        assert!(matches!(
            controller.state(),
            QueryConsoleState::Running { .. }
        ));
    }

    #[test]
    fn row_limit_cycle_stays_inside_engine_page_contract() {
        assert_eq!(ROW_LIMITS, [25, 50, 100, 200, MAX_QUERY_ROWS]);
        assert!(ROW_LIMITS
            .iter()
            .all(|limit| (1..=MAX_QUERY_ROWS).contains(limit)));
    }

    fn query_column(name: &str, data_type: &str) -> TableColumnRecord {
        TableColumnRecord {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        }
    }

    fn query_chunk(
        kind: ColumnKind,
        strings: Vec<String>,
        ints: Vec<i64>,
        truncated_bitmap: Vec<u8>,
    ) -> ColumnChunk {
        ColumnChunk {
            kind,
            null_bitmap: vec![],
            int64_values: ints,
            float64_values: vec![],
            string_values: strings,
            binary_values: vec![],
            truncated_bitmap,
        }
    }

    fn two_row_page() -> (Vec<TableColumnRecord>, Vec<ColumnChunk>) {
        (
            vec![query_column("id", "bigint"), query_column("note", "text")],
            vec![
                query_chunk(ColumnKind::SignedInteger, vec![], vec![7, 8], vec![]),
                query_chunk(
                    ColumnKind::Text,
                    vec!["first".into(), "second".into()],
                    vec![],
                    vec![],
                ),
            ],
        )
    }

    fn query_grid_at(
        table_key: &str,
        schema_generation: u64,
        offset: u64,
        columns: Vec<TableColumnRecord>,
        chunks: Vec<ColumnChunk>,
    ) -> GridState {
        let column_count = chunks.len() as u32;
        let row_count = chunks
            .first()
            .map(|chunk| chunk.int64_values.len().max(chunk.string_values.len()) as u32)
            .unwrap_or(0);
        let page = TablePageRecord {
            columns: Some(columns),
            column_chunks: chunks,
            offset,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count,
            column_count,
            schema_generation,
            effective_sort: None,
        };
        let prepared =
            prepare_page_with_timestamps(table_key, &page, None, TimestampDisplayMode::Raw, 0)
                .expect("fixture page is well formed");
        let mut grid = GridState::default();
        grid.install_page(prepared);
        grid
    }

    fn grid_values(grid: &GridState) -> Vec<Vec<Option<String>>> {
        (0..grid.row_count())
            .map(|row| {
                (0..grid.column_count())
                    .map(|column| grid.raw_cell_value(row, column).map(str::to_owned))
                    .collect()
            })
            .collect()
    }

    #[derive(Default)]
    struct InspectorHost {
        model: Option<QueryInspectorModel>,
        filter: TextEdit,
        grid: GridState,
    }

    impl QueryInspectorHost for InspectorHost {
        fn query_inspector(&self) -> Option<&QueryInspectorModel> {
            self.model.as_ref()
        }
        fn query_inspector_mut(&mut self) -> &mut Option<QueryInspectorModel> {
            &mut self.model
        }
        fn query_inspector_filter(&self) -> &TextEdit {
            &self.filter
        }
        fn query_inspector_filter_mut(&mut self) -> &mut TextEdit {
            &mut self.filter
        }
        fn query_inspector_grid(&self) -> &GridState {
            &self.grid
        }
    }

    #[test]
    fn query_inspector_projects_only_bounded_preview_values() {
        let (columns, mut chunks) = two_row_page();
        chunks[1].truncated_bitmap = vec![0b0000_0001];
        let grid = query_grid_at("query:p:d:7", 3, 0, columns, chunks);
        let model = capture_query_inspector(&grid, 0).expect("row 0 is in the bounded page");

        assert_eq!(model.table_key, "query:p:d:7");
        assert_eq!(model.schema_generation, Some(3));
        assert_eq!(model.row_number(), 1);
        assert_eq!(model.fields.len(), 2);
        assert_eq!(model.fields[0].value.as_deref(), Some("7"));
        assert_eq!(model.fields[0].copy_value(), "7");
        assert!(!model.fields[0].truncated);

        // The full value is never resolved: a truncated field copies exactly
        // the bounded preview held in memory.
        assert!(model.fields[1].truncated);
        assert_eq!(model.fields[1].value.as_deref(), Some("first"));
        assert_eq!(model.fields[1].copy_value(), "first");
        assert_eq!(model.fields[1].rendered_value.as_deref(), Some("first …"));
        assert!(capture_query_inspector(&grid, 99).is_none());
    }

    #[test]
    fn query_inspector_field_copies_null_as_text_without_a_fetch() {
        let field = QueryInspectorField {
            column_name: "note".into(),
            data_type: "text".into(),
            value: None,
            rendered_value: None,
            truncated: false,
            is_primary_key: false,
            value_style: InspectorValueStyle::Plain,
            mode_label: None,
            secondary_text: None,
            caption: None,
        };
        assert_eq!(field.copy_value(), "NULL");
    }

    #[test]
    fn query_inspector_mounts_null_as_plain_null_not_sql_null() {
        let (columns, chunks) = two_row_page();
        let grid = query_grid_at("query:p:d:1", 1, 0, columns, chunks);
        let mut model = capture_query_inspector(&grid, 0).unwrap();
        model.fields[1].value = None;
        model.fields[1].rendered_value = None;
        let host = InspectorHost {
            model: Some(model),
            filter: TextEdit::new(""),
            grid,
        };
        let mut runtime = Runtime::new(
            host,
            |host, _cx| query_inspector_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let texts = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .collect::<Vec<_>>();
        assert!(
            texts.iter().any(|text| text == "NULL"),
            "a null cell must display NULL: {texts:?}"
        );
        assert!(
            texts.iter().all(|text| text != "SQL NULL"),
            "SQL NULL must never reach the user: {texts:?}"
        );
    }

    #[test]
    fn query_inspector_does_not_display_the_column_data_type_chip() {
        let (columns, chunks) = two_row_page();
        let grid = query_grid_at("query:p:d:1", 1, 0, columns, chunks);
        let model = capture_query_inspector(&grid, 0).expect("row 0 is in the bounded page");
        assert_eq!(
            model.fields[0].data_type, "bigint",
            "type stays in the model"
        );

        let host = InspectorHost {
            model: Some(model),
            filter: TextEdit::new(""),
            grid,
        };
        let mut runtime = Runtime::new(
            host,
            |host, _cx| query_inspector_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let texts = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .collect::<Vec<_>>();
        assert!(
            texts.iter().all(|text| text != "bigint" && text != "text"),
            "the right panel must not show data types: {texts:?}"
        );
        assert!(texts.iter().any(|text| text == "id"));
    }

    #[test]
    fn query_inspector_field_copy_canonicalizes_json_and_preserves_other_bytes() {
        fn field(value: Option<&str>) -> QueryInspectorField {
            QueryInspectorField {
                column_name: "payload".into(),
                data_type: "JSON".into(),
                value: value.map(str::to_owned),
                rendered_value: None,
                truncated: false,
                is_primary_key: false,
                value_style: InspectorValueStyle::Plain,
                mode_label: None,
                secondary_text: None,
                caption: None,
            }
        }

        assert_eq!(
            field(Some(" { \"a\" : [ 1, 2 ], \"b\" : 2 } ")).copy_value(),
            r#"{"a":[1,2],"b":2}"#
        );
        assert_eq!(field(Some("ordinary  text")).copy_value(), "ordinary  text");
        assert_eq!(field(Some("7")).copy_value(), "7");
        assert_eq!(field(None).copy_value(), "NULL");
    }

    #[test]
    fn query_inspector_hook_and_navigation_never_mutate_the_grid() {
        let (columns, chunks) = two_row_page();
        let grid = query_grid_at("query:p:d:1", 1, 0, columns, chunks);
        let before = grid_values(&grid);
        let mut host = InspectorHost {
            model: None,
            filter: TextEdit::new(""),
            grid,
        };

        inspect_query_row(&mut host, 1, &mut Tx::default());
        assert_eq!(host.model.as_ref().unwrap().row_index, 1);
        step_query_inspector(&mut host, 1);
        assert_eq!(
            host.model.as_ref().unwrap().row_index,
            1,
            "clamped to last row"
        );
        step_query_inspector(&mut host, -1);
        assert_eq!(host.model.as_ref().unwrap().row_index, 0);
        assert_eq!(grid_values(&host.grid), before);
        assert_eq!(host.grid.table_key(), "query:p:d:1");
        close_query_inspector(&mut host);
        assert!(host.model.is_none());
    }

    #[test]
    fn query_inspector_rejects_stale_and_other_context_rows() {
        let (columns, chunks) = two_row_page();
        let grid = query_grid_at("query:p:d:1", 1, 0, columns.clone(), chunks.clone());
        let model = capture_query_inspector(&grid, 0).unwrap();
        assert!(query_inspector_is_current(&model, &grid));

        // A different query generation reuses the same columns but has a
        // generation-scoped table key: this row belongs to another result.
        let other_result = query_grid_at("query:p:d:2", 1, 0, columns.clone(), chunks.clone());
        assert!(!query_inspector_is_current(&model, &other_result));

        // A new schema generation in the same context invalidates the snapshot.
        let new_schema = query_grid_at("query:p:d:1", 2, 0, columns.clone(), chunks.clone());
        assert!(!query_inspector_is_current(&model, &new_schema));

        // Same table key and schema, but a later page: row identity changed.
        let later_page = query_grid_at("query:p:d:1", 1, 25, columns.clone(), chunks.clone());
        assert!(!query_inspector_is_current(&model, &later_page));

        // A browse grid holding identical rows is still a different context.
        let browse_grid = query_grid_at("p/db/table", 1, 0, columns, chunks);
        assert!(!query_inspector_is_current(&model, &browse_grid));
    }

    fn result_page(row_count: u32, has_more: bool) -> TablePageRecord {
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
    fn load_more_dispatches_a_continuation_request_and_installs_the_accumulated_page() {
        let context = QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture-db".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let mut host = QueryRunHost {
            model: QueryConsoleModel::default(),
            context: Some(context),
            dispatched: Vec::new(),
            installed: Vec::new(),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        let generation = host.dispatched[0].generation;

        let store = std::sync::Arc::new(my_dbms_ffi::QueryContinuationStore::new());
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(25, true),
                statements_completed: 1,
                continuation_guard: Some(store.guard(3)),
                rerun_notice: None,
            }),
        );
        assert_eq!(host.model.result_rows, 25);
        assert!(host.model.has_more);
        assert_eq!(host.installed.len(), 1);

        load_more(&mut host);
        assert_eq!(host.dispatched.len(), 2);
        let more_request = &host.dispatched[1];
        assert_eq!(more_request.generation, generation);
        let fetch = more_request.continuation.as_ref().unwrap();
        assert_eq!(fetch.continuation_id, 3);
        assert_eq!(fetch.loaded_rows, 25);
        assert!(host.model.load_more_in_flight);

        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert!(!host.model.load_more_in_flight);
        assert_eq!(host.model.result_rows, 50);
        assert!(!host.model.has_more);
        assert_eq!(host.installed.len(), 2);
        assert_eq!(host.installed[1].row_count, 50);
    }

    #[test]
    fn a_failed_load_more_keeps_the_successful_run_and_its_page() {
        let mut host = QueryRunHost::default();
        host.model.has_more = true;
        host.model.load_more_in_flight = true;
        query_completed(&mut host, 0, Err(my_dbms_ffi::ExplorerError::InvalidQuery));
        assert!(!host.model.load_more_in_flight);
        assert!(host.model.has_more);
        assert!(host.model.error.is_some());
        assert!(matches!(
            host.model.controller.state(),
            QueryConsoleState::Idle
        ));
    }

    #[test]
    fn cancelled_run_installs_partial_page_and_preserves_the_stop_notice() {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1; SELECT 2;");
        run(&mut host, StatementSelection::All);
        let generation = host.dispatched[0].generation;
        stop(&mut host);
        let cancel_notice = host.model.message.clone();

        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(3, true),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: Some(crate::query::PARTIAL_RESULT_NOTICE.to_owned()),
            }),
        );

        assert_eq!(host.installed.len(), 1);
        assert_eq!(host.installed[0].row_count, 3);
        assert_eq!(host.model.result_rows, 3);
        assert!(
            !host.model.has_more,
            "the dropped continuation cannot be paged"
        );
        assert!(host.model.message.starts_with(&cancel_notice));
        assert!(host
            .model
            .message
            .contains(crate::query::PARTIAL_RESULT_NOTICE));
        assert!(host.model.error.is_none());
        assert!(matches!(
            host.model.controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));

        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(3, true),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: Some(crate::query::PARTIAL_RESULT_NOTICE.to_owned()),
            }),
        );
        assert_eq!(host.installed.len(), 1, "a partial page is accepted once");
    }

    #[test]
    fn a_terminal_query_failure_drops_the_previous_rows_and_result_identity() {
        let mut host = history_host();
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        let generation = host.dispatched[0].generation;
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(4, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert_eq!(host.model.result_rows, 4);
        assert_eq!(host.model.last_run_sql, "SELECT 1");
        assert_eq!(host.installed.len(), 1);

        host.model.editor = TextEdit::new("SELECT bad");
        run(&mut host, StatementSelection::Current);
        let failed_generation = host.dispatched[1].generation;
        query_completed(
            &mut host,
            failed_generation,
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        );

        assert_eq!(host.model.result_rows, 0);
        assert!(!host.model.has_more);
        assert!(!host.model.result_is_status_page);
        assert!(host.model.last_run_sql.is_empty());
        assert!(!host.model.last_run_from_selection);
        assert!(host.model.error.is_some());
        assert_eq!(host.cleared, 1, "the host grid was cleared once");
        assert_eq!(host.installed.len(), 1, "no stale page was installed again");
    }

    #[test]
    fn only_a_continuation_install_is_flagged_for_the_host() {
        let mut host = QueryRunHost {
            context: Some(QueryContext {
                profile_id: "p1".into(),
                database: "db_a".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            }),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        let generation = host.dispatched[0].generation;
        let store = std::sync::Arc::new(my_dbms_ffi::QueryContinuationStore::new());
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(25, true),
                statements_completed: 1,
                continuation_guard: Some(store.guard(5)),
                rerun_notice: None,
            }),
        );
        load_more(&mut host);
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert_eq!(
            host.installed_as_continuation,
            vec![false, true],
            "a fresh run closes find, a continuation page keeps it"
        );
        assert!(
            !host.model.installing_continuation_page,
            "the one-shot flag cannot leak into a later install"
        );
    }

    fn history_host() -> QueryRunHost {
        QueryRunHost {
            context: Some(QueryContext {
                profile_id: "p1".into(),
                database: "db_a".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            }),
            ..QueryRunHost::default()
        }
    }

    #[test]
    fn completed_runs_are_recorded_once_with_status_and_metadata() {
        let mut host = history_host();
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        let generation = host.dispatched[0].generation;
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(7, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );

        assert_eq!(host.history.len_for("p1", "db_a"), 1);
        let entry = host.history.recent("p1", "db_a").next().unwrap();
        assert_eq!(entry.sql.as_ref(), "SELECT 1");
        assert_eq!(entry.status, HistoryStatus::Success);
        assert_eq!(entry.row_count, 7);
        assert_eq!(entry.profile_id, "p1");
        assert_eq!(entry.database, "db_a");

        // A repeated (stale) completion must not create a second entry.
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(7, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert_eq!(host.history.len_for("p1", "db_a"), 1);

        // A failed run is recorded too, with zero rows and failure status.
        host.model.editor = TextEdit::new("SELECT bad");
        run(&mut host, StatementSelection::Current);
        let failed_generation = host.dispatched[1].generation;
        query_completed(
            &mut host,
            failed_generation,
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        );
        assert_eq!(host.history.len_for("p1", "db_a"), 2);
        let newest = host.history.recent("p1", "db_a").next().unwrap();
        assert_eq!(newest.sql.as_ref(), "SELECT bad");
        assert_eq!(newest.status, HistoryStatus::Failure);
        assert_eq!(newest.row_count, 0);
    }

    #[test]
    fn load_more_completion_does_not_add_a_second_history_entry() {
        let mut host = history_host();
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        let generation = host.dispatched[0].generation;
        let store = std::sync::Arc::new(my_dbms_ffi::QueryContinuationStore::new());
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(25, true),
                statements_completed: 1,
                continuation_guard: Some(store.guard(9)),
                rerun_notice: None,
            }),
        );
        assert_eq!(host.history.len_for("p1", "db_a"), 1);

        load_more(&mut host);
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page: result_page(50, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert_eq!(
            host.history.len_for("p1", "db_a"),
            1,
            "a continuation page is not a new run"
        );
    }

    #[test]
    fn rerun_from_history_goes_through_the_editor_validator_and_policy_path() {
        let mut host = history_host();
        host.set_query_history_open(true);
        let sql = "SELECT 1; SELECT 2;";
        rerun_history_sql(&mut host, sql.to_owned());

        assert!(!host.query_history_open());
        assert_eq!(host.model.editor.text, sql);
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(
            host.dispatched[0].statements,
            ["SELECT 1", "SELECT 2"],
            "rerun must pass through the same statement splitter/validator as Run"
        );
        assert_eq!(host.model.last_run_sql, "SELECT 1\nSELECT 2");
        assert_eq!(host.model.last_run_sql, host.dispatched[0].sent_sql());
    }

    #[test]
    fn history_insert_text_adds_one_blank_line_after_the_statement_at_the_caret() {
        let source = "SELECT 1;\nSELECT 2;";
        let (text, caret) = history_insert_text(source, 3, "SELECT 9;");
        assert_eq!(text, "SELECT 1;\n\nSELECT 9;\nSELECT 2;");
        assert_eq!(&text[caret..], "\nSELECT 2;");

        let (text, caret) = history_insert_text("SELECT 1;", 9, "SELECT 9;");
        assert_eq!(text, "SELECT 1;\n\nSELECT 9;");
        assert_eq!(caret, text.len());

        let (text, _) = history_insert_text("", 0, "SELECT 9;");
        assert_eq!(text, "SELECT 9;");

        let source = "SELECT 'é';\nSELECT 2;";
        let caret = source.find('é').unwrap() + 1;
        let (text, _) = history_insert_text(source, caret, "SELECT 9;");
        assert_eq!(text, "SELECT 'é';\n\nSELECT 9;\nSELECT 2;");
    }

    #[test]
    fn insert_history_sql_keeps_the_editor_and_places_the_caret_without_dispatching() {
        let mut host = history_host();
        let mut editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        editor.set_caret(4);
        host.model.editor = editor;
        host.set_query_history_open(true);
        insert_history_sql(&mut host, "SELECT 9;".to_owned());
        assert_eq!(host.model.editor.text, "SELECT 1;\n\nSELECT 9;\nSELECT 2;");
        assert_eq!(host.model.editor.focus, "SELECT 1;\n\nSELECT 9;".len());
        assert!(host.dispatched.is_empty());
        assert!(!host.query_history_open());
    }

    #[test]
    fn history_rows_keep_preview_ink_clear_of_the_action_buttons() {
        let mut host = history_host();
        host.history.record(HistoryEntry {
            sql: "SELECT * FROM a_very_long_table_name WHERE some_column LIKE '%shendage%' AND other_column = 42;".into(),
            started_at: Duration::from_millis(1),
            elapsed_ms: 2,
            row_count: 1,
            status: HistoryStatus::Success,
            database: "db_a".into(),
            profile_id: "p1".into(),
        });
        let mut runtime = rune::Runtime::new(
            host,
            |host, _cx| history_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let insert = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-history-insert-0"))
            .expect("insert button")
            .rect;
        let preview = elements
            .iter()
            .find(|e| {
                e.role == "text"
                    && e.path.contains("query-history-row-0")
                    && e.text
                        .as_deref()
                        .is_some_and(|text| text.starts_with("SELECT"))
            })
            .expect("history preview")
            .rect;
        assert!(
            preview[0] + preview[2] <= insert[0],
            "preview overlaps Insert: {preview:?} vs {insert:?}"
        );
    }

    #[test]
    fn history_list_is_one_roving_tab_stop_and_rows_carry_the_actions() {
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        let mut host = history_host();
        for index in 0..20 {
            host.history.record(HistoryEntry {
                sql: format!("SELECT {index};").into(),
                started_at: Duration::from_millis(index),
                elapsed_ms: 1,
                row_count: 1,
                status: HistoryStatus::Success,
                database: "db_a".into(),
                profile_id: "p1".into(),
            });
        }
        host.set_query_history_open(true);
        let mut runtime = Runtime::new(
            host,
            |host, _cx| history_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.set_full_keyboard_access(false);
        runtime.frame(0.0);

        let mut stops: Vec<String> = Vec::new();
        for _ in 0..12 {
            if let Some(focused) = runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
                .filter(|key| key.starts_with("query-history-row-"))
            {
                if stops.contains(&focused) {
                    break;
                }
                stops.push(focused);
            }
            runtime.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            runtime.frame(1.0 / 60.0);
        }
        assert_eq!(
            stops.len(),
            1,
            "20 rows with 4 actions each are one Tab stop: {stops:?}"
        );

        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.model.history_highlight, 1);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .and_then(|element| element.key)
            .expect("Down keeps a row focused");
        assert_eq!(focused, "query-history-row-1");

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.model.editor.text, "SELECT 18;",
            "Enter inserts the focused row's SQL"
        );
        assert!(!runtime.state.history_open);
    }

    #[test]
    fn history_row_shows_the_truncation_hint_only_for_capped_sql() {
        let mut host = history_host();
        host.history.record(HistoryEntry {
            sql: "SELECT 1".into(),
            started_at: Duration::from_millis(1),
            elapsed_ms: 2,
            row_count: 1,
            status: HistoryStatus::Success,
            database: "db_a".into(),
            profile_id: "p1".into(),
        });
        let oversized = format!(
            "SELECT '{}'",
            "é".repeat(crate::query_history::MAX_SQL_BYTES_PER_ENTRY)
        );
        host.history.record(HistoryEntry {
            sql: oversized.into(),
            started_at: Duration::from_millis(2),
            elapsed_ms: 3,
            row_count: 1,
            status: HistoryStatus::Success,
            database: "db_a".into(),
            profile_id: "p1".into(),
        });
        let mut runtime = rune::Runtime::new(
            host,
            |host, _cx| history_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let hint = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-history-truncated-0"))
            .expect("truncation hint on the capped row");
        assert!(hint.rect[2] > 0.0);
        assert!(hint.path.contains("query-history-row-0"));
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("query-history-truncated-1")),
            "an uncapped row shows no hint"
        );
    }

    #[test]
    fn running_a_snippet_goes_through_the_single_statement_validator() {
        let mut host = history_host();
        let stored = "  SELECT * FROM orders\n WHERE total > 1000;  ";
        run_snippet_sql(&mut host, stored.to_owned());
        assert_eq!(
            host.model.editor.text, stored,
            "exact SQL is loaded for review"
        );
        assert_eq!(host.dispatched.len(), 1);
        assert_eq!(
            host.dispatched[0].statements,
            ["SELECT * FROM orders\n WHERE total > 1000"],
            "the validated statement, not a raw bypass, is dispatched"
        );
        assert_eq!(
            host.model.last_run_sql,
            "SELECT * FROM orders\n WHERE total > 1000"
        );
    }

    #[test]
    fn multi_statement_snippet_is_refused_before_dispatch() {
        let mut host = history_host();
        run_snippet_sql(&mut host, "SELECT 1; SELECT 2".to_owned());
        assert!(host.dispatched.is_empty());
        assert_eq!(
            host.model.error.as_deref(),
            Some("Snippets must contain exactly one statement.")
        );
    }

    #[test]
    fn save_from_history_uses_exact_sql_and_persists_the_name() {
        let mut host = history_host();
        let sql = "SELECT  'a' \nFROM t;  ";
        begin_save_snippet(&mut host, sql);
        let draft = host.model.snippet_draft.clone().expect("draft is open");
        assert_eq!(draft.sql, sql, "exact stored bytes, never normalized");

        commit_save_snippet(&mut host);
        assert!(host.saved.is_empty(), "a name is required");
        assert_eq!(
            host.model.snippet_error.as_deref(),
            Some("Enter a name for this snippet.")
        );

        host.model.snippet_name = TextEdit::new("Orders");
        commit_save_snippet(&mut host);
        assert_eq!(host.saved.len(), 1);
        assert_eq!(host.saved[0].name, "Orders");
        assert_eq!(host.saved[0].sql, sql);
        assert!(host.model.snippet_draft.is_none());
        assert!(host.model.snippet_error.is_none());
    }

    #[test]
    fn save_from_history_cancel_and_persistence_error_keep_sql_out_of_messages() {
        let mut host = history_host();
        begin_save_snippet(&mut host, "SELECT 1");
        cancel_save_snippet(&mut host);
        assert!(host.model.snippet_draft.is_none());
        assert!(host.saved.is_empty());

        host.save_error = Some("Could not save the snippet.".into());
        begin_save_snippet(&mut host, "SELECT secret_hash FROM users");
        host.model.snippet_name = TextEdit::new("Secrets");
        commit_save_snippet(&mut host);
        assert!(
            host.model.snippet_draft.is_some(),
            "a failed save keeps the prompt open"
        );
        assert_eq!(
            host.model.snippet_error.as_deref(),
            Some("Could not save the snippet.")
        );
        assert!(host.saved.is_empty());
    }

    #[test]
    fn history_save_button_opens_the_naming_modal() {
        let mut host = history_host();
        host.history.record(HistoryEntry {
            sql: "SELECT  'a' \nFROM t;  ".into(),
            started_at: Duration::from_millis(1),
            elapsed_ms: 2,
            row_count: 1,
            status: HistoryStatus::Success,
            database: "db_a".into(),
            profile_id: "p1".into(),
        });
        host.set_query_history_open(true);
        let mut runtime = rune::Runtime::new(
            host,
            |host, _cx| history_view(host, &Kit::neutral(true)),
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let button = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("query-history-save-0"))
            .expect("save from history button")
            .rect;
        let (x, y) = (button[0] + button[2] / 2.0, button[1] + button[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.05);
        assert_eq!(
            runtime.state.model.snippet_draft.as_ref().unwrap().sql,
            "SELECT  'a' \nFROM t;  "
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("snippet-name-card")));
    }

    #[derive(Default)]
    struct StopHost {
        model: QueryConsoleModel,
        context: Option<QueryContext>,
        dispatched: Vec<(String, u64)>,
    }

    impl QueryConsoleHost for StopHost {
        fn query_model(&self) -> &QueryConsoleModel {
            &self.model
        }
        fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
            &mut self.model
        }
        fn query_context(&self) -> Option<QueryContext> {
            self.context.clone()
        }
        fn dispatch_query(&mut self, _: QueryExecutionRequest) {}
        fn stop_query_worker(&mut self, _: u64) {}
        fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
        fn dispatch_stop_server_query(&mut self, profile_id: String, generation: u64) {
            self.dispatched.push((profile_id, generation));
        }
    }

    impl CompletionHost for StopHost {
        fn completion_state(&self) -> &CompletionState {
            &self.model.completion
        }
        fn completion_state_mut(&mut self) -> &mut CompletionState {
            &mut self.model.completion
        }
        fn completion_snapshot(
            &self,
        ) -> Option<crate::query::query_completion::CompletionSnapshot> {
            None
        }
        fn dispatch_completion(&mut self, _: crate::query::QueryCompletionRequest) {}
    }

    fn stop_host(engine: my_dbms_ffi::ProfileEngine) -> StopHost {
        let mut host = StopHost {
            context: Some(QueryContext {
                profile_id: "profile-1".into(),
                database: "tenant".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            }),
            ..Default::default()
        };
        host.model.controller.set_engine(engine);
        host.model.editor = TextEdit::new("SELECT 1");
        host
    }

    fn start_run(host: &mut StopHost) -> u64 {
        let context = host.context.clone().unwrap();
        match host.model.controller.prepare(
            &context,
            "SELECT 1",
            0,
            StatementSelection::Current,
            25,
        ) {
            PrepareQuery::Dispatch(request) => request.generation,
            other => panic!("unexpected: {other:?}"),
        }
    }

    fn server_stop_mounted(
        engine: my_dbms_ffi::ProfileEngine,
        running: bool,
        unavailable: bool,
    ) -> bool {
        let mut host = stop_host(engine);
        if running {
            start_run(&mut host);
        }
        if unavailable {
            host.model
                .server_cancel_unavailable
                .insert("profile-1".to_owned());
        }
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-stop-server"))
    }

    #[test]
    fn command_period_cancels_a_running_query() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        start_run(&mut host);
        host.model.editor.focused = true;
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(matches!(
            runtime.state.model.controller.state(),
            QueryConsoleState::Running { .. }
        ));

        runtime.key(KeyEvent {
            key: Key::Command('.'),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert!(!matches!(
            runtime.state.model.controller.state(),
            QueryConsoleState::Running { .. }
        ));
        assert!(runtime.state.model.message.contains("Stop requested"));
    }

    #[test]
    fn failed_continuation_shows_variant_copy_and_disables_load_more() {
        for (failure, expected) in [
            (
                crate::query::ContinuationFailure::Expired,
                "Result expired — rerun the query",
            ),
            (
                crate::query::ContinuationFailure::Unknown,
                "Continuation token is no longer valid — rerun the query",
            ),
            (
                crate::query::ContinuationFailure::RerunRequired,
                "A live tab's buffer was evicted — rerun to continue",
            ),
        ] {
            let mut host = FormatHost::default();
            let context = QueryContext {
                profile_id: "p".into(),
                database: "d".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            };
            let request = match host.model.controller.prepare(
                &context,
                "SELECT 1",
                0,
                StatementSelection::Current,
                25,
            ) {
                PrepareQuery::Dispatch(request) => request,
                other => panic!("unexpected: {other:?}"),
            };
            request.token.set_continuation_failure(failure);
            host.model.active_token = Some(request.token.clone());
            host.model.load_more_in_flight = true;

            query_completed(
                &mut host,
                request.generation,
                Err(my_dbms_ffi::ExplorerError::InvalidQuery),
            );
            assert_eq!(host.model.error.as_deref(), Some(expected));
            assert!(host.model.load_more_unavailable);
            assert!(
                host.model.active_token.is_none(),
                "a failed continuation must not strand the run token and pause auto-refresh"
            );
            load_more(&mut host);
            assert!(
                !host.model.load_more_in_flight,
                "Load more stays disabled until the user reruns"
            );

            let mut runtime = Runtime::new(
                host,
                |state, cx| {
                    let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                    view(state, cx, &kit)
                },
                (900.0, 620.0),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            assert!(runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("query-load-more")));
        }
    }

    #[test]
    fn open_action_uses_the_exact_stored_sql() {
        #[derive(Default)]
        struct OpenHost {
            model: QueryConsoleModel,
            opened: Vec<String>,
        }
        impl QueryConsoleHost for OpenHost {
            fn query_model(&self) -> &QueryConsoleModel {
                &self.model
            }
            fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
                &mut self.model
            }
            fn query_context(&self) -> Option<QueryContext> {
                None
            }
            fn dispatch_query(&mut self, _: QueryExecutionRequest) {}
            fn stop_query_worker(&mut self, _: u64) {}
            fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
            fn open_sql_in_new_console_tab(&mut self, sql: String) {
                self.opened.push(sql);
            }
        }
        let mut host = OpenHost::default();
        host.model.last_run_sql = "SELECT  1;\n-- exact  ".into();
        open_in_new_console_tab(&mut host);
        assert_eq!(host.opened, ["SELECT  1;\n-- exact  "]);

        host.model.last_run_sql.clear();
        open_in_new_console_tab(&mut host);
        assert_eq!(host.opened.len(), 1, "no empty tab on an idle console");
    }

    #[test]
    fn prefilled_tab_uses_the_host_hook_without_running_or_accepting_multi_statement_text() {
        #[derive(Default)]
        struct PrefillHost {
            model: QueryConsoleModel,
            opened: Vec<String>,
        }
        impl QueryConsoleHost for PrefillHost {
            fn query_model(&self) -> &QueryConsoleModel {
                &self.model
            }
            fn query_model_mut(&mut self) -> &mut QueryConsoleModel {
                &mut self.model
            }
            fn query_context(&self) -> Option<QueryContext> {
                None
            }
            fn dispatch_query(&mut self, _: QueryExecutionRequest) {}
            fn stop_query_worker(&mut self, _: u64) {}
            fn install_query_page(&mut self, _: my_dbms_ffi::TablePageRecord) {}
            fn open_sql_in_new_console_tab(&mut self, sql: String) {
                self.opened.push(sql);
            }
        }
        let mut host = PrefillHost::default();
        let sql = "SELECT * FROM `db`.`events` LIMIT 100".to_owned();
        assert!(open_prefilled_sql_in_new_console_tab(
            &mut host,
            sql.clone()
        ));
        assert_eq!(host.opened, [sql]);
        assert!(
            host.model.last_run_sql.is_empty(),
            "prefill never records a run"
        );
        assert!(!open_prefilled_sql_in_new_console_tab(
            &mut host,
            "SELECT 1; SELECT 2".into()
        ));
        assert!(!open_prefilled_sql_in_new_console_tab(
            &mut host,
            "DELETE FROM events".into()
        ));
        assert_eq!(host.opened.len(), 1, "invalid text opens no tab");
    }

    #[test]
    fn server_stop_is_mysql_only_and_only_while_running() {
        assert!(
            !server_stop_mounted(my_dbms_ffi::ProfileEngine::MySql, false, false),
            "idle hides the action"
        );
        assert!(
            server_stop_mounted(my_dbms_ffi::ProfileEngine::MySql, true, false),
            "running MySQL shows the action"
        );
        assert!(
            !server_stop_mounted(my_dbms_ffi::ProfileEngine::D1, true, false),
            "a running D1 query has no KILL action"
        );
    }

    #[test]
    fn server_stop_dispatch_uses_the_active_profile_id_and_generation() {
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        let generation = start_run(&mut host);
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("query-stop-server"))
            .expect("mounted server stop action")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(0.1);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.dispatched,
            vec![("profile-1".to_owned(), generation)]
        );
        assert!(
            matches!(
                runtime.state.model.controller.state(),
                QueryConsoleState::Running { .. }
            ),
            "server stop does not cancel the local run"
        );
    }

    #[test]
    fn server_stop_hides_after_permission_denied_or_invalid_query_and_resets_on_new_run() {
        for result in [
            Ok(my_dbms_ffi::MysqlCancelOutcome::PermissionDenied),
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        ] {
            let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
            let generation = start_run(&mut host);
            server_cancel_completed(&mut host, generation, "profile-1".to_owned(), result);
            assert!(host.model.server_cancel_unavailable.contains("profile-1"));
            assert!(!server_stop_mounted(
                my_dbms_ffi::ProfileEngine::MySql,
                true,
                true
            ));

            let settled = generation;
            query_completed(
                &mut host,
                settled,
                Ok(QueryRunResult {
                    page: result_page(1, false),
                    statements_completed: 1,
                    continuation_guard: None,
                    rerun_notice: None,
                }),
            );
            run(&mut host, StatementSelection::Current);
            assert!(host.model.server_cancel_unavailable.is_empty());
            assert!(server_stop_mounted(
                my_dbms_ffi::ProfileEngine::MySql,
                true,
                false
            ));
        }
    }

    #[test]
    fn stale_server_cancel_completion_is_ignored() {
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        let generation = start_run(&mut host);
        server_cancel_completed(
            &mut host,
            generation.wrapping_sub(1),
            "profile-1".to_owned(),
            Ok(my_dbms_ffi::MysqlCancelOutcome::PermissionDenied),
        );
        assert!(host.model.server_cancel_unavailable.is_empty());
    }

    #[test]
    fn stop_hands_off_the_pre_cancel_generation_and_keeps_a_stop_grace() {
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        let generation = start_run(&mut host);
        stop(&mut host);
        assert_eq!(
            host.dispatched,
            vec![("profile-1".to_owned(), generation)],
            "the engine receives the generation before cancel bumps it"
        );
        assert_eq!(host.model.server_cancel_fence_generation, Some(generation));
        assert!(host.model.server_cancel_grace_until.is_some());
        assert!(matches!(
            host.model.controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));
        assert_eq!(
            host.model.message,
            "Stop requested; an active database call may finish in the background."
        );
    }

    #[test]
    fn server_stop_refusal_does_not_hide_the_action_on_another_profile() {
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        let generation = start_run(&mut host);
        server_cancel_completed(
            &mut host,
            generation,
            "profile-1".to_owned(),
            Ok(my_dbms_ffi::MysqlCancelOutcome::PermissionDenied),
        );
        assert!(host.model.server_cancel_unavailable.contains("profile-1"));
        host.context = Some(QueryContext {
            profile_id: "profile-2".into(),
            database: "tenant".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        });
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-stop-server")));
    }

    #[test]
    fn existing_cancel_path_is_unchanged() {
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        start_run(&mut host);
        stop(&mut host);
        assert!(matches!(
            host.model.controller.state(),
            QueryConsoleState::Cancelled { .. }
        ));
        assert_eq!(
            host.model.message,
            "Stop requested; an active database call may finish in the background."
        );
    }

    fn running_query_host() -> QueryRunHost {
        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        run(&mut host, StatementSelection::Current);
        host
    }

    fn query_console_runtime(
        host: QueryRunHost,
        size: (f32, f32),
        reduced: bool,
    ) -> Runtime<QueryRunHost> {
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            size,
            Env::new(true, 1.0),
        );
        if reduced {
            runtime.set_system_reduced_motion(true);
        }
        runtime.frame(0.0);
        runtime
    }

    fn mounted_keys<H: 'static>(runtime: &Runtime<H>) -> Vec<String> {
        runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect()
    }

    #[test]
    fn running_query_mounts_a_spinner_beside_the_unchanged_loading_text() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let runtime = query_console_runtime(running_query_host(), size, false);
            assert!(
                mounted_keys(&runtime)
                    .iter()
                    .any(|key| key == "query-running-spinner"),
                "spinner mounted at {size:?}"
            );
            let visible = runtime
                .elements()
                .iter()
                .filter_map(|element| element.text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(visible.contains("Running query…"));
        }
    }

    #[test]
    fn query_spinner_is_removed_on_completion_and_on_failure() {
        let mut completed = running_query_host();
        let generation = completed.dispatched[0].generation;
        query_completed(
            &mut completed,
            generation,
            Ok(QueryRunResult {
                page: result_page(1, false),
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        let runtime = query_console_runtime(completed, (900.0, 620.0), false);
        assert!(!mounted_keys(&runtime)
            .iter()
            .any(|key| key.starts_with("query-running-spinner")));

        let mut failed = running_query_host();
        let generation = failed.dispatched[0].generation;
        query_completed(
            &mut failed,
            generation,
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        );
        let runtime = query_console_runtime(failed, (1280.0, 800.0), false);
        assert!(!mounted_keys(&runtime)
            .iter()
            .any(|key| key.starts_with("query-running-spinner")));
    }

    #[test]
    fn error_line_numbers_are_read_from_mysql_and_d1_messages() {
        assert_eq!(error_line_number("... near 'SELEC' at line 2"), Some(2));
        assert_eq!(error_line_number("Line: 12:5: syntax error"), Some(12));
        assert_eq!(error_line_number("LINE 7"), Some(7));
        assert_eq!(error_line_number("line 0"), None);
        assert_eq!(error_line_number("online 3 is not a line"), None);
        assert_eq!(error_line_number("syntax error near SELEC"), None);
    }

    #[test]
    fn query_error_keeps_its_full_text_is_copyable_and_jumps_to_the_line() {
        let error = format!(
            "Query failed: You have an error in your SQL syntax; check the manual that \
             corresponds to your MySQL server version for the right syntax to use near \
             '{}' at line 2",
            "SELEC id FROM customers WHERE note = '".to_owned() + &"x".repeat(200) + "'"
        );
        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1;\nSELEC id FROM customers;");
        host.model.error = Some(error.clone());
        host.model.message = "Run failed.".into();

        let clipboard = rune::clipboard::memory();
        let mut runtime = Runtime::new(
            host,
            |state, cx| {
                let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
                view(state, cx, &kit)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        let status = mounted_element(&runtime, "query-status-copy");
        assert_eq!(status.text.as_deref(), Some(error.as_str()));
        assert_eq!(
            status.help.as_deref(),
            Some(error.as_str()),
            "a clipped error keeps its full text in the tooltip"
        );

        let press = |runtime: &mut Runtime<QueryRunHost>, key: &str| {
            let rect = mounted_element(runtime, key).rect;
            let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            runtime.pointer_down(point.0, point.1);
            runtime.pointer_up(point.0, point.1);
            runtime.frame(1.0 / 60.0);
        };
        press(&mut runtime, "query-copy-error");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(error.as_str())
        );

        press(&mut runtime, "query-error-jump");
        assert_eq!(runtime.state.model.editor.focus, "SELECT 1;\n".len());
        assert!(runtime.state.model.editor.focused);
    }

    #[test]
    fn reduced_motion_query_spinner_is_static_without_an_animated_loop() {
        let runtime = query_console_runtime(running_query_host(), (900.0, 620.0), true);
        let keys = mounted_keys(&runtime);
        assert!(keys.iter().any(|key| key == "query-running-spinner-static"));
        assert!(!keys.iter().any(|key| key == "query-running-spinner"));
    }

    fn completion_host(count: usize) -> QueryRunHost {
        use my_dbms_ffi::{SqlCompletionKind, SqlCompletionRecord};

        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT us");
        host.model.editor.set_caret("SELECT us".len());
        host.model.completion.items = (0..count)
            .map(|index| SqlCompletionRecord {
                kind: SqlCompletionKind::Table,
                label: format!("item{index:02}"),
                detail: String::new(),
            })
            .collect();
        host.model.completion.visible = true;
        host
    }

    fn mounted_element(rt: &Runtime<QueryRunHost>, key: &str) -> rune::runtime::ElementInfo {
        rt.elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing mounted element {key}"))
    }

    #[test]
    fn completion_popup_mounts_every_item_inside_a_bounded_scroller() {
        use crate::query::MAX_COMPLETIONS;

        let runtime =
            query_console_runtime(completion_host(MAX_COMPLETIONS), (900.0, 620.0), false);
        let keys = mounted_keys(&runtime);
        assert!(keys.iter().any(|key| key == COMPLETION_LIST_KEY));
        for index in 0..MAX_COMPLETIONS {
            assert!(
                keys.iter().any(|key| key == &completion_row_key(index)),
                "completion row {index} was not mounted"
            );
        }

        let popup = mounted_element(&runtime, COMPLETION_LIST_KEY);
        assert!(
            popup.rect[3] <= 182.0,
            "popup must stay bounded: {:?}",
            popup.rect
        );
        let overflow = mounted_element(&runtime, &completion_row_key(MAX_COMPLETIONS - 1));
        assert!(
            overflow.rect[1] >= popup.rect[1] + popup.rect[3] - 1.0,
            "the last row must overflow the bounded scroller: {:?} in {:?}",
            overflow.rect,
            popup.rect
        );
    }

    #[test]
    fn arrow_navigation_past_row_six_reveals_the_selected_row() {
        use crate::query::MAX_COMPLETIONS;
        use rune::KeyEvent;

        let mut runtime =
            query_console_runtime(completion_host(MAX_COMPLETIONS), (900.0, 620.0), false);
        let popup = mounted_element(&runtime, COMPLETION_LIST_KEY);
        let offscreen = mounted_element(&runtime, &completion_row_key(20));
        assert!(
            offscreen.rect[1] >= popup.rect[1] + popup.rect[3] - 1.0,
            "row 20 starts below the popup viewport"
        );

        runtime.update(|host, tx| {
            for _ in 0..20 {
                assert!(handle_editor_key(host, &KeyEvent::from(Key::Down), tx));
            }
            assert_eq!(host.model.completion.selected_index, 20);
        });
        runtime.frame(0.0);

        let popup = mounted_element(&runtime, COMPLETION_LIST_KEY);
        let selected = mounted_element(&runtime, &completion_row_key(20));
        assert!(
            selected.scrolled[1] > 0.0,
            "down-arrow navigation must scroll the popup: {:?}",
            selected.scrolled
        );
        assert!(
            selected.rect[1] >= popup.rect[1] - 1.0
                && selected.rect[1] + selected.rect[3] <= popup.rect[1] + popup.rect[3] + 1.0,
            "row 20 must be revealed: {:?} in {:?}",
            selected.rect,
            popup.rect
        );

        runtime.update(|host, tx| {
            for _ in 0..13 {
                assert!(handle_editor_key(host, &KeyEvent::from(Key::Up), tx));
            }
            assert_eq!(host.model.completion.selected_index, 7);
        });
        runtime.frame(0.0);

        let popup = mounted_element(&runtime, COMPLETION_LIST_KEY);
        let selected = mounted_element(&runtime, &completion_row_key(7));
        assert!(
            selected.rect[1] >= popup.rect[1] - 1.0
                && selected.rect[1] + selected.rect[3] <= popup.rect[1] + popup.rect[3] + 1.0,
            "up-arrow navigation past row six must reveal row 7: {:?} in {:?}",
            selected.rect,
            popup.rect
        );
        assert!(
            selected.scrolled[1] < 20.0 * 24.0,
            "moving back up must scroll the popup back toward the top: {:?}",
            selected.scrolled
        );
    }

    #[test]
    fn statement_status_page_mounts_a_status_label() {
        let mut host = running_query_host();
        let generation = host.dispatched[0].generation;
        let mut page = result_page(1, false);
        page.column_count = 1;
        page.columns = Some(vec![query_column("result", "text")]);
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page,
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert!(host.model.result_is_status_page);
        let runtime = query_console_runtime(host, (900.0, 620.0), false);
        let label = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("query-statement-status"))
            .expect("statement status label");
        assert_eq!(label.text.as_deref(), Some("Statement completed"));

        let mut host = running_query_host();
        let generation = host.dispatched[0].generation;
        let mut page = result_page(1, false);
        page.column_count = 1;
        page.columns = Some(vec![query_column("id", "bigint")]);
        query_completed(
            &mut host,
            generation,
            Ok(QueryRunResult {
                page,
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            }),
        );
        assert!(!host.model.result_is_status_page);
        let runtime = query_console_runtime(host, (900.0, 620.0), false);
        assert!(!mounted_keys(&runtime)
            .iter()
            .any(|key| key == "query-statement-status"));
    }

    #[test]
    fn row_limit_select_offers_all_values_and_applies_the_chosen_one() {
        let mut host = QueryRunHost::default();
        host.model.row_limit = 50;
        let mut runtime = query_console_runtime(host, (900.0, 620.0), false);
        let trigger = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("query-row-limit-trigger"))
            .expect("row limit select trigger");
        assert_eq!(trigger.label.as_deref(), Some("Query row limit"));
        assert!(runtime.elements().iter().any(|element| {
            element.key.as_deref() == Some("value")
                && element.text.as_deref() == Some("Default limit: 50")
        }));

        runtime.update(|host, _| host.model.row_limit_select_open = true);
        runtime.frame(1.0 / 60.0);
        for value in ["25", "50", "100", "200", "500"] {
            let label = format!("Default limit: {value}");
            assert!(
                runtime.elements().iter().any(|element| {
                    element.role == "option" && element.label.as_deref() == Some(&label)
                }),
                "row limit option {label} is missing"
            );
        }
        let option = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "option" && element.label.as_deref() == Some("Default limit: 500")
            })
            .expect("500 option");
        let (x, y) = (
            option.rect[0] + option.rect[2] / 2.0,
            option.rect[1] + option.rect[3] / 2.0,
        );
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.model.row_limit, 500);
        assert!(!runtime.state.model.row_limit_select_open);
    }

    #[test]
    fn copy_or_cut_sql_uses_selection_or_the_whole_line() {
        let source = "SELECT 1;\nSELECT 2;";
        let (copied, unchanged, caret) = copy_or_cut_sql(source, 12, 12, false);
        assert_eq!(copied, "SELECT 2;");
        assert_eq!(unchanged, source);
        assert_eq!(caret, 12);

        let (copied, cut, caret) = copy_or_cut_sql(source, 12, 12, true);
        assert_eq!(copied, "SELECT 2;");
        assert_eq!(cut, "SELECT 1;\n");
        assert_eq!(caret, 10);

        let (copied, cut, caret) = copy_or_cut_sql(source, 0, 9, true);
        assert_eq!(copied, "SELECT 1;");
        assert_eq!(cut, "\nSELECT 2;");
        assert_eq!(caret, 0);

        let (copied, cut, _) = copy_or_cut_sql("SELECT 1;", 4, 4, true);
        assert_eq!(copied, "SELECT 1;");
        assert_eq!(cut, "");
    }

    #[test]
    fn editor_keybindings_copy_and_cut_lines_and_selections() {
        use rune::{Key, KeyEvent, Mods};
        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        host.model.editor.set_caret(12);
        let mut tx = Tx::default();
        let chord = |key: char| KeyEvent {
            key: Key::Command(key),
            mods: Mods {
                cmd: true,
                ..Default::default()
            },
        };

        assert!(handle_editor_key(&mut host, &chord('c'), &mut tx));
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");

        assert!(handle_editor_key(&mut host, &chord('x'), &mut tx));
        assert_eq!(host.model.editor.text, "SELECT 1;\n");
        assert_eq!(host.model.editor.focus, 10);

        host.model
            .editor
            .replace_text("SELECT 1;\nSELECT 2;".to_owned());
        host.model.editor.set_selection(0, 9);
        assert!(handle_editor_key(&mut host, &chord('x'), &mut tx));
        assert_eq!(host.model.editor.text, "\nSELECT 2;");
        assert_eq!(host.model.editor.focus, 0);
        assert!(host.dispatched.is_empty());
    }

    #[test]
    fn sql_comment_toggle_preserves_indentation_and_caret() {
        let source = "  SELECT 1;\n  SELECT 2;";
        let (commented, caret) = toggle_sql_comment(source, 5);
        assert_eq!(commented, "  -- SELECT 1;\n  SELECT 2;");
        assert!(caret >= 8);

        let (restored, _) = toggle_sql_comment(&commented, 8);
        assert_eq!(restored, source);
    }

    #[test]
    fn line_jump_resolves_one_based_lines_and_keeps_invalid_input() {
        let source = "SELECT 1;\n\nSELECT 😀;\n";
        assert_eq!(line_start_for_number(source, 0), None);
        assert_eq!(line_start_for_number(source, 1), Some(0));
        assert_eq!(line_start_for_number(source, 2), Some(10));
        assert_eq!(line_start_for_number(source, 3), Some(11));
        assert_eq!(line_start_for_number(source, 5), None);

        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new(source);
        host.model.goto_line = TextEdit::new("3");
        goto_editor_line(&mut host);
        assert_eq!(host.model.editor.focus, "SELECT 1;\n\n".len());
        assert!(host.model.editor.focused);
        assert!(host.model.goto_line.text.is_empty());

        host.model.goto_line = TextEdit::new("not-a-line");
        goto_editor_line(&mut host);
        assert_eq!(host.model.goto_line.text, "not-a-line");
        assert_eq!(host.model.editor.focus, "SELECT 1;\n\n".len());
    }

    #[test]
    fn go_to_line_returns_runtime_focus_to_the_sql_editor() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = QueryRunHost {
            context: Some(selection_context()),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        host.model.goto_line = TextEdit::new("2");
        host.model.goto_line.focused = true;
        let mut runtime = query_console_runtime(host, (900.0, 620.0), false);
        let goto_path = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .map(|element| element.path)
            .expect("a focused go-to-line input");
        assert!(
            goto_path.contains("query-goto-line"),
            "the line field should own Enter initially: {goto_path}"
        );

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        runtime.frame(1.0 / 60.0);

        let editor = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("sql-editor"))
            .expect("SQL editor");
        assert!(editor.focused, "valid jump must move native runtime focus");
        assert_eq!(runtime.state.model.editor.focus, "SELECT 1;\n".len());
        assert!(!runtime.state.model.goto_line.focused);
    }

    #[test]
    fn control_g_moves_runtime_focus_to_the_go_to_line_field() {
        use rune::{Key, KeyEvent, Mods};

        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1");
        host.model.editor.focused = true;
        let mut runtime = query_console_runtime(host, (900.0, 620.0), false);
        assert!(runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .is_some_and(|element| element.path.contains("sql-editor")));

        runtime.key(KeyEvent {
            key: Key::Text("g".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        let focused_path = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .map(|element| element.path)
            .expect("a focused field after Control-G");
        assert!(focused_path.contains("query-goto-line"), "{focused_path}");
    }

    #[test]
    fn editor_toolbar_actions_stay_in_one_row_and_fit_at_900() {
        let controls = [
            "query-run-current",
            "query-run-menu-trigger",
            "query-format",
            "query-explain",
            "query-explain-menu-trigger",
            "query-export",
            "query-export-menu-trigger",
            "query-editor-tools-trigger",
            "query-goto-line",
        ];
        for size in [(620.0, 620.0), (900.0, 620.0)] {
            let runtime = query_console_runtime(QueryRunHost::default(), size, false);
            let elements = runtime.elements();
            let toolbar = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("query-toolbar"))
                .expect("query toolbar");
            let rect = toolbar.rect;
            for key in controls {
                let element = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing toolbar element {key} at {size:?}"));
                // One row at every width: the control sits inside the toolbar's
                // band, and inside its horizontal span when the row fits.
                assert!(
                    element.rect[1] >= rect[1] - 0.01
                        && element.rect[1] + element.rect[3] <= rect[1] + rect[3] + 0.01,
                    "{key} leaves the toolbar row at {size:?}: {:?} in {:?}",
                    element.rect,
                    rect
                );
                assert!(
                    element.rect[0] >= rect[0] - 0.01
                        && element.rect[0] + element.rect[2] <= rect[0] + rect[2] + 0.01,
                    "{key} escapes the toolbar at {size:?}: {:?} in {:?}",
                    element.rect,
                    rect
                );
            }
        }
    }

    #[test]
    fn editor_transform_tools_are_single_undoable_edits() {
        let mut host = QueryRunHost::default();
        host.model.editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        host.model.editor.set_caret(2);

        apply_editor_tool(&mut host, "Comment line (⌘/)");
        assert_eq!(host.model.editor.text, "-- SELECT 1;\nSELECT 2;");
        host.model.editor.undo();
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");

        apply_editor_tool(&mut host, "Duplicate line (⇧⌥↓)");
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 1;\nSELECT 2;");
        host.model.editor.undo();
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");

        apply_editor_tool(&mut host, "Move line down (⌥↓)");
        assert_eq!(host.model.editor.text, "SELECT 2;\nSELECT 1;");
        host.model.editor.undo();
        assert_eq!(host.model.editor.text, "SELECT 1;\nSELECT 2;");
    }

    #[test]
    fn option_arrows_move_and_duplicate_the_line_under_the_caret() {
        let source = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let (moved, caret) = move_sql_line(source, 12, true, false);
        assert_eq!(moved, "SELECT 2;\nSELECT 1;\nSELECT 3;");
        assert!(caret < 12);

        let (moved, caret) = move_sql_line(source, 12, false, false);
        assert_eq!(moved, "SELECT 1;\nSELECT 3;\nSELECT 2;");
        assert!(caret > 12);

        let (copied, caret) = move_sql_line(source, 12, true, true);
        assert_eq!(copied, "SELECT 2;\nSELECT 1;\nSELECT 2;\nSELECT 3;");
        assert!(caret < 12);

        let (copied, caret) = move_sql_line(source, 12, false, true);
        assert_eq!(copied, "SELECT 1;\nSELECT 2;\nSELECT 2;\nSELECT 3;");
        assert_eq!(
            caret, 12,
            "duplicate down leaves the caret on the original line"
        );

        let (same, caret) = move_sql_line("SELECT 1;", 2, true, false);
        assert_eq!(same, "SELECT 1;");
        assert_eq!(caret, 2);
    }

    #[test]
    fn editor_keybindings_comment_and_reorder_lines_without_running() {
        use rune::{Key, KeyEvent, Mods};
        let mut host = QueryRunHost::default();
        host.context = Some(QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: ProfileAccessMode::ReadWrite,
        });
        host.model.editor = TextEdit::new("SELECT 1;\nSELECT 2;");
        host.model.editor.set_caret(2);
        let mut tx = Tx::default();

        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Command('/'),
                mods: Mods {
                    cmd: true,
                    ..Default::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.model.editor.text, "-- SELECT 1;\nSELECT 2;");

        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Down,
                mods: Mods {
                    alt: true,
                    ..Default::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.model.editor.text, "SELECT 2;\n-- SELECT 1;");
        host.model.editor.set_caret(2);

        assert!(handle_editor_key(
            &mut host,
            &KeyEvent {
                key: Key::Down,
                mods: Mods {
                    alt: true,
                    shift: true,
                    ..Default::default()
                },
            },
            &mut tx
        ));
        assert_eq!(host.model.editor.text, "SELECT 2;\nSELECT 2;\n-- SELECT 1;");
        assert!(host.dispatched.is_empty());
    }

    #[test]
    fn idle_prompt_shows_the_suggestions_second_line() {
        let runtime = query_console_runtime(QueryRunHost::default(), (900.0, 620.0), false);
        let second_line = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("query-idle-prompt-suggestions"))
            .expect("idle suggestions line");
        assert_eq!(
            second_line.text.as_deref(),
            Some("Suggestions include keywords, tables, and columns of referenced tables.")
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.text.as_deref() == Some(IDLE_PROMPT)));
    }

    #[test]
    fn completion_timing_sums_all_three_bounded_page_metrics() {
        let mut page = result_page(1, false);
        assert_eq!(
            completion_message_with_timing("1 statement complete · 1 row".into(), &page),
            "1 statement complete · 1 row"
        );
        page.connection_acquire_ms = 7;
        page.metadata_ms = 3;
        page.query_decode_ms = 12;
        assert_eq!(
            completion_message_with_timing("done".into(), &page),
            "done · 22 ms"
        );
    }

    #[test]
    fn activity_spinner_switches_between_a_live_loader_and_a_static_ring() {
        fn static_view(_: &(), cx: &mut Cx<()>) -> El {
            activity_spinner(
                &crate::settings_view::appearance::base_kit_for_cx(cx),
                true,
                "activity",
            )
        }
        fn animated_view(_: &(), cx: &mut Cx<()>) -> El {
            activity_spinner(
                &crate::settings_view::appearance::base_kit_for_cx(cx),
                false,
                "activity",
            )
        }
        let mut static_runtime = Runtime::new((), static_view, (400.0, 300.0), Env::new(true, 1.0));
        static_runtime.frame(0.0);
        let static_elements = static_runtime.elements();
        assert!(static_elements
            .iter()
            .any(|element| element.key.as_deref() == Some("activity-static")));
        assert!(static_elements
            .iter()
            .any(|element| element.role == "progressbar"
                && element.label.as_deref() == Some("Loading")));
        let mut animated_runtime =
            Runtime::new((), animated_view, (400.0, 300.0), Env::new(true, 1.0));
        animated_runtime.frame(0.0);
        let animated = animated_runtime.elements();
        assert!(animated
            .iter()
            .any(|element| element.key.as_deref() == Some("activity")));
        assert!(!animated
            .iter()
            .any(|element| element.key.as_deref() == Some("activity-static")));
    }

    #[test]
    fn editor_revision_tracks_text_and_selection_but_not_unrelated_fields() {
        let mut model = QueryConsoleModel::default();
        let initial = model.editor_revision();
        assert_eq!(model.editor_revision(), initial);
        model.editor.anchor = 1;
        model.editor.focus = 4;
        assert_ne!(model.editor_revision(), initial);
        let selected = model.editor_revision();
        model.editor_edit_mut().text = "SELECT 2".into();
        assert_ne!(model.editor_revision(), selected);
    }

    #[test]
    fn frame_revision_hashes_at_most_constant_metadata_per_frame() {
        let mut model = QueryConsoleModel::default();
        // ~200 KB: large enough that hashing the text per frame would show up.
        model.editor = TextEdit::new("SELECT id FROM users WHERE tenant = 1;\n".repeat(5_000));
        let first = model.editor_revision();
        assert_eq!(
            model.editor_revision(),
            first,
            "an idle frame repeats the same O(1) fingerprint"
        );

        // Same length and selection, different content: a per-frame text hash
        // would change, an O(1) fingerprint cannot.
        model.editor.text = model.editor.text.replace("tenant = 1", "tenant = 2");
        assert_eq!(
            model.editor_revision(),
            first,
            "the per-frame fingerprint must not hash the document text"
        );

        // Only an actual edit, which bumps the revision, invalidates it.
        model.editor_edit_mut();
        assert_ne!(model.editor_revision(), first);
    }

    #[test]
    fn default_host_hooks_are_inert_for_hosts_without_those_features() {
        let mut host = FormatHost::default();
        host.clear_query_result();
        host.dismiss_completion();
        host.dispatch_explain(crate::query::ExplainExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            sql: "SELECT 1".into(),
            analyze: false,
            token: crate::query::QueryExecutionToken::new(),
        });
        host.open_sql_in_new_console_tab("SELECT 1".into());
        host.dispatch_stop_server_query("p".into(), 1);
        host.record_query_history(HistoryEntry {
            sql: "SELECT 1".into(),
            started_at: Duration::from_millis(1),
            elapsed_ms: 2,
            row_count: 1,
            status: crate::query_history::HistoryStatus::Success,
            database: "d".into(),
            profile_id: "p".into(),
        });
        assert!(host.query_history().is_none());
        assert!(!host.query_history_open());
        host.set_query_history_open(true);
        assert_eq!(host.save_snippet(SnippetDraft::new("SELECT 1")), Ok(()));
        let mut tx = Tx::default();
        assert!(!host.route_editor_escape(&mut tx));
        assert!(host.model.editor.text.is_empty());
    }

    #[test]
    fn server_cancel_completion_handles_every_outcome_and_fences_stale_generations() {
        for (result, expected) in [
            (
                Ok(my_dbms_ffi::MysqlCancelOutcome::PermissionDenied),
                "Server-side stop is unavailable for this connection.",
            ),
            (
                Err(my_dbms_ffi::ExplorerError::InvalidQuery),
                "Server-side stop is unavailable for this connection.",
            ),
            (
                Ok(my_dbms_ffi::MysqlCancelOutcome::Killed),
                "Stop on server was sent.",
            ),
            (
                Ok(my_dbms_ffi::MysqlCancelOutcome::AlreadyFinished),
                "The query had already finished on the server.",
            ),
            (
                Err(my_dbms_ffi::ExplorerError::Persistence),
                "Could not stop the query on the server.",
            ),
        ] {
            let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
            server_cancel_completed(&mut host, 0, "profile-1".into(), result);
            assert_eq!(host.model.message, expected);
            assert!(host.model.server_cancel_fence_generation.is_none());
            assert!(host.model.server_cancel_grace_until.is_none());
        }
        let mut host = stop_host(my_dbms_ffi::ProfileEngine::MySql);
        let stale = host.model.controller.generation().wrapping_add(100);
        server_cancel_completed(
            &mut host,
            stale,
            "profile-1".into(),
            Ok(my_dbms_ffi::MysqlCancelOutcome::Killed),
        );
        assert_eq!(
            host.model.message, IDLE_PROMPT,
            "a stale completion is ignored"
        );
    }

    #[test]
    fn explain_actions_and_plan_toggles_change_only_the_controller_flags() {
        let mut host = FormatHost::default();
        run_explain(&mut host);
        assert_eq!(
            host.model.error.as_deref(),
            Some("Choose a connected profile and database first.")
        );

        let mut host = QueryRunHost {
            context: Some(QueryContext {
                profile_id: "p".into(),
                database: "d".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            }),
            ..QueryRunHost::default()
        };
        host.model.editor = TextEdit::new("SELECT 1");
        toggle_plan_visible(&mut host);
        assert!(host.model.controller.explain_visible());
        toggle_plan_visible(&mut host);
        assert!(!host.model.controller.explain_visible());
        run_explain(&mut host);
        assert_eq!(host.model.message, "Building query plan…");
        assert!(host.model.error.is_none());
        assert!(!host.model.controller.explain_analyze());
    }

    #[test]
    fn explain_completion_clears_the_loading_message() {
        let mut host = QueryRunHost::default();
        host.context = Some(QueryContext {
            profile_id: "p".into(),
            database: "d".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        });
        host.model.editor = TextEdit::new("SELECT 1");
        run_explain(&mut host);
        assert_eq!(host.model.message, "Building query plan…");
        let generation = host.model.controller.generation();
        explain_completed(
            &mut host,
            generation,
            Ok(ExplainPlan {
                root: None,
                node_count: 0,
                truncated: false,
                analyze: false,
            }),
        );
        assert_ne!(host.model.message, "Building query plan…");
        assert!(!host.model.controller.explain_running());

        run_explain(&mut host);
        let generation = host.model.controller.generation();
        explain_completed(
            &mut host,
            generation,
            Err(my_dbms_ffi::ExplorerError::OperationTimedOut),
        );
        assert_ne!(host.model.message, "Building query plan…");
    }

    #[test]
    fn completion_label_colors_match_the_native_kind_palette() {
        let primary = crate::theme::color("#123456");
        for (kind, light, dark) in [
            (
                my_dbms_ffi::SqlCompletionKind::Keyword,
                "#FF2D55",
                "#FF375F",
            ),
            (my_dbms_ffi::SqlCompletionKind::Table, "#007AFF", "#0A84FF"),
        ] {
            assert_eq!(
                completion_label_color(kind, false, primary),
                crate::theme::color(light)
            );
            assert_eq!(
                completion_label_color(kind, true, primary),
                crate::theme::color(dark)
            );
        }
        assert_eq!(
            completion_label_color(my_dbms_ffi::SqlCompletionKind::Column, true, primary),
            primary
        );
    }

    #[test]
    fn selected_text_is_clamped_to_the_actual_editor_buffer() {
        let mut model = QueryConsoleModel::default();
        model.editor = TextEdit::new("SELECT 1");
        model.editor.anchor = 2;
        model.editor.focus = 999;
        assert_eq!(selected_text(&model), "LECT 1");
        model.editor.anchor = 0;
        model.editor.focus = 0;
        assert_eq!(selected_text(&model), "");
    }
}
