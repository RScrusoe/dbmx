//! State and worker dispatch for the explicit schema diagnostics scan.
//!
//! The scan is never started by a lifecycle hook: [`request`] takes an intent
//! token that only the user-facing button constructs. No result is persisted;
//! the snapshot lives in memory and is dropped on a profile/database change.

use crate::overview::cross_tenant_compare::compare_error_message;
use crate::*;
use my_dbms_ffi::{triggers::TriggerRecord, ExplorerError, SchemaFindingRecord, SchemaScanRecord};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// F5 process-lifetime object-name catalog cache. Never written to disk, never
/// keyed by anything but the active (profile, database) pair, and only filled by
/// an explicit palette load/refresh.
pub(crate) mod object_catalog {
    use my_dbms_ffi::object_search::ObjectCatalog;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};

    type Key = (String, String);

    #[derive(Default)]
    struct Cache {
        entries: HashMap<Key, ObjectCatalog>,
        context: Option<Key>,
    }

    fn cache() -> &'static Mutex<Cache> {
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(Cache::default()))
    }

    /// Advances on every store/invalidate so palette candidate memos can key
    /// on catalog identity without hashing every object name.
    fn revision_counter() -> &'static AtomicU64 {
        static REVISION: AtomicU64 = AtomicU64::new(0);
        &REVISION
    }

    pub(crate) fn revision() -> u64 {
        revision_counter().load(Ordering::Relaxed)
    }

    /// Returns a snapshot only when it belongs to the current context. A
    /// profile/database change drops stale entries so nothing can bleed across
    /// tenants; a first use returns `None` and is the only implicit load point.
    pub(crate) fn cached(profile: &str, database: &str) -> Option<ObjectCatalog> {
        let key = (profile.to_owned(), database.to_owned());
        let mut cache = cache().lock().unwrap_or_else(|error| error.into_inner());
        if cache.context.as_ref() != Some(&key) {
            revision_counter().fetch_add(1, Ordering::Relaxed);
            cache.entries.clear();
            cache.context = Some(key.clone());
        }
        cache.entries.get(&key).cloned()
    }

    /// Installs a catalog after an explicit load or refresh.
    pub(crate) fn store(profile: &str, database: &str, catalog: ObjectCatalog) {
        revision_counter().fetch_add(1, Ordering::Relaxed);
        let key = (profile.to_owned(), database.to_owned());
        let mut cache = cache().lock().unwrap_or_else(|error| error.into_inner());
        cache.context = Some(key.clone());
        cache.entries.insert(key, catalog);
    }

    /// Explicit refresh: drops every process-lifetime entry.
    pub(crate) fn invalidate() {
        revision_counter().fetch_add(1, Ordering::Relaxed);
        let mut cache = cache().lock().unwrap_or_else(|error| error.into_inner());
        cache.entries.clear();
        cache.context = None;
    }
}

const SCAN_UNAVAILABLE: &str =
    "Schema scan is unavailable — the engine is not ready. Reconnect, then retry.";
const TRIGGERS_UNAVAILABLE: &str =
    "Triggers are unavailable — the engine is not ready. Reconnect, then retry.";

pub(crate) fn scan_unavailable_message() -> &'static str {
    SCAN_UNAVAILABLE
}

pub(crate) fn scan_error_message(error: &ExplorerError) -> String {
    format!("Schema scan failed: {}", compare_error_message(error))
}

/// In-memory state of one explicit scan. Bounded by the engine's finding cap.
#[derive(Default)]
pub(crate) struct ScanState {
    pub data: Option<SchemaScanRecord>,
    pub loading: bool,
    pub error: Option<String>,
    /// True when an explicit click reached an engine/handle that was not ready.
    pub unavailable: bool,
    pub generation: u64,
    /// Profile and database the snapshot (or in-flight request) belongs to.
    pub identity: Option<(String, String)>,
    /// Shared flag flipped on context change so the worker's bounded scan
    /// stops early and returns a partial, `truncated` record.
    pub cancellation: Option<Arc<AtomicBool>>,
}

/// Explicit user intent. The private field means a background or lifecycle
/// path cannot start a scan by accident.
pub(crate) struct ScanIntent(());

impl ScanIntent {
    pub(crate) fn from_user_action() -> Self {
        Self(())
    }
}

pub(crate) fn scan_identity(s: &State) -> Option<(String, String)> {
    Some((s.profile.clone()?, s.database.clone()?))
}

pub(crate) fn is_current(scan: &ScanState, s: &State) -> bool {
    scan.identity.is_some() && scan.identity == scan_identity(s)
}

pub(crate) fn invalidate(scan: &mut ScanState) {
    if let Some(token) = scan.cancellation.take() {
        token.store(true, Ordering::Release);
    }
    scan.data = None;
    scan.error = None;
    scan.unavailable = false;
    scan.loading = false;
    scan.identity = None;
    next_generation(&mut scan.generation);
}

/// Runs the scan on a worker from an explicit user action only.
pub(crate) fn request(s: &mut State, _intent: ScanIntent) {
    if s.overview.scan.loading {
        return;
    }
    let Some(identity) = scan_identity(s) else {
        return;
    };
    let (Some(engine), Some(profile), Some(database)) =
        (s.engine.clone(), s.profile.clone(), s.database.clone())
    else {
        mark_unavailable(s);
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        mark_unavailable(s);
        return;
    };
    let generation = next_generation(&mut s.overview.scan.generation);
    let cancelled = Arc::new(AtomicBool::new(false));
    let scan_cancelled = Arc::clone(&cancelled);
    s.overview.scan.loading = true;
    s.overview.scan.error = None;
    s.overview.scan.unavailable = false;
    s.overview.scan.data = None;
    s.overview.scan.identity = Some(identity.clone());
    s.overview.scan.cancellation = Some(cancelled);
    std::thread::spawn(move || {
        let result = engine.scan_schema_with_cancel(profile, database, scan_cancelled.as_ref());
        handle.update(move |s, _| complete(s, identity, generation, result));
    });
}

fn mark_unavailable(s: &mut State) {
    let scan = &mut s.overview.scan;
    scan.loading = false;
    scan.data = None;
    scan.unavailable = true;
    scan.error = Some(SCAN_UNAVAILABLE.into());
}

pub(crate) fn complete(
    s: &mut State,
    identity: (String, String),
    generation: u64,
    result: Result<SchemaScanRecord, ExplorerError>,
) {
    if s.overview.scan.generation != generation
        || s.overview.scan.identity.as_ref() != Some(&identity)
    {
        return;
    }
    if !is_current(&s.overview.scan, s) {
        s.overview.scan.loading = false;
        return;
    }
    s.overview.scan.loading = false;
    s.overview.scan.unavailable = false;
    s.overview.scan.cancellation = None;
    match result {
        Ok(data) => s.overview.scan.data = Some(data),
        Err(error) => s.overview.scan.error = Some(scan_error_message(&error)),
    }
}

/// Exact copy payload for one suggested fix. Copying never executes SQL.
pub(crate) fn suggestion_text(finding: &SchemaFindingRecord) -> Option<&str> {
    finding.suggested_sql.as_deref()
}

// -- F4 phase 1: on-demand, read-only triggers for one table ----------------

/// In-memory state of one explicit trigger read. No durable state and no
/// automatic fetch: only [`request_triggers`] / [`request_triggers_for_target`]
/// can start one, and both require a private user-action intent.
#[derive(Default)]
pub(crate) struct TriggerState {
    pub data: Option<Vec<TriggerRecord>>,
    pub loading: bool,
    pub error: Option<String>,
    pub unavailable: bool,
    pub generation: u64,
    /// Profile, database and table the snapshot or in-flight read belongs to.
    pub identity: Option<(String, String, String)>,
    /// Flipped on context change so the worker's bounded read stops early.
    pub cancellation: Option<Arc<AtomicBool>>,
}

/// Explicit user intent. The private field keeps lifecycle and background
/// paths from starting a trigger read by accident.
pub(crate) struct TriggerIntent(());

impl TriggerIntent {
    pub(crate) fn from_user_action() -> Self {
        Self(())
    }
}

pub(crate) fn trigger_identity(s: &State) -> Option<(String, String, String)> {
    Some((s.profile.clone()?, s.database.clone()?, s.table.clone()?))
}

/// Redacted, action-specific copy for a failed trigger read. No SQL or server
/// text can reach this mapping: the FFI error enum carries no such data.
pub(crate) fn trigger_error_message(error: &ExplorerError) -> &'static str {
    match error {
        ExplorerError::OperationTimedOut => "Triggers could not be read in time. Try again.",
        ExplorerError::Connection | ExplorerError::Initialization => {
            "Triggers are unavailable on this connection. Reconnect and try again."
        }
        ExplorerError::InvalidQuery | ExplorerError::ReadOnly => {
            "Trigger metadata cannot be read with this connection policy."
        }
        ExplorerError::ProfileNotFound | ExplorerError::InvalidProfile => {
            "The connection profile is invalid. Choose a valid profile and try again."
        }
        ExplorerError::Persistence | ExplorerError::InvalidConnectionTimeout => {
            "Application state could not be read. Try again."
        }
        ExplorerError::QueryDecode => "Trigger metadata could not be decoded. Try again.",
        ExplorerError::Explorer
        | ExplorerError::InvalidCellUpdate
        | ExplorerError::InvalidRowDelete
        | ExplorerError::RowCountMismatch => {
            "Triggers could not be read. Check the connection and try again."
        }
    }
}

/// Drops every in-process trigger artifact and stops an in-flight read.
pub(crate) fn invalidate_triggers(state: &mut TriggerState) {
    if let Some(flag) = state.cancellation.take() {
        flag.store(true, Ordering::Release);
    }
    state.data = None;
    state.error = None;
    state.unavailable = false;
    state.loading = false;
    state.identity = None;
    next_generation(&mut state.generation);
}

/// Overview action: reads triggers for the table currently on screen.
pub(crate) fn request_triggers(s: &mut State, _intent: TriggerIntent) {
    let Some(identity) = trigger_identity(s) else {
        return;
    };
    begin_trigger_request(s, identity);
}

/// Table context-menu action: targets the row's table explicitly and opens the
/// overview so the existing read-only viewer is visible. Still one table, on
/// demand, with the same fencing as the overview path.
pub(crate) fn request_triggers_for_target(
    s: &mut State,
    intent: TriggerIntent,
    profile: String,
    database: String,
    table: String,
) {
    s.route = Route::Overview;
    // The current-table path carries the same identity as the menu target;
    // routing through it keeps the explicit-action contract in one place.
    if trigger_identity(s).as_ref() == Some(&(profile.clone(), database.clone(), table.clone())) {
        request_triggers(s, intent);
        return;
    }
    begin_trigger_request(s, (profile, database, table));
}

fn begin_trigger_request(s: &mut State, identity: (String, String, String)) {
    let engine = s.engine.clone();
    let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone()));
    let state = &mut s.overview.triggers;
    if state.loading {
        return;
    }
    state.identity = Some(identity.clone());
    state.error = None;
    state.unavailable = false;
    state.data = None;
    let (Some(engine), Some(handle)) = (engine, handle) else {
        state.loading = false;
        state.unavailable = true;
        state.error = Some(TRIGGERS_UNAVAILABLE.into());
        return;
    };
    let generation = next_generation(&mut state.generation);
    let flag = Arc::new(AtomicBool::new(false));
    let worker_flag = Arc::clone(&flag);
    state.loading = true;
    state.cancellation = Some(flag);
    let (profile, database, table) = identity.clone();
    std::thread::spawn(move || {
        let result =
            engine.triggers_for_table_with_cancel(profile, database, table, worker_flag.as_ref());
        handle.update(move |s, _| complete_triggers(s, identity, generation, result));
    });
}

pub(crate) fn complete_triggers(
    s: &mut State,
    identity: (String, String, String),
    generation: u64,
    result: Result<Vec<TriggerRecord>, ExplorerError>,
) {
    let state = &mut s.overview.triggers;
    if state.generation != generation || state.identity.as_ref() != Some(&identity) {
        return;
    }
    state.loading = false;
    state.unavailable = false;
    state.cancellation = None;
    match result {
        Ok(data) => state.data = Some(data),
        Err(error) => state.error = Some(trigger_error_message(&error).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::SchemaFindingSeverity;

    fn finding() -> SchemaFindingRecord {
        SchemaFindingRecord {
            check_id: "redundant-index".into(),
            severity: SchemaFindingSeverity::Notice,
            object_name: "events.ix_old".into(),
            explanation: "Two indexes cover the same columns.".into(),
            suggested_sql: None,
        }
    }

    #[test]
    fn object_catalog_loads_once_refreshes_explicitly_and_never_bleeds_contexts() {
        object_catalog::invalidate();
        assert!(object_catalog::cached("p", "d").is_none());
        object_catalog::store(
            "p",
            "d",
            my_dbms_ffi::object_search::ObjectCatalog {
                rows_examined: 1,
                ..Default::default()
            },
        );
        assert_eq!(
            object_catalog::cached("p", "d").map(|catalog| catalog.rows_examined),
            Some(1),
            "first use loads once, later use reads the cached snapshot"
        );
        assert!(
            object_catalog::cached("p", "other").is_none(),
            "a database change drops the old snapshot"
        );
        object_catalog::store(
            "p",
            "other",
            my_dbms_ffi::object_search::ObjectCatalog {
                rows_examined: 2,
                ..Default::default()
            },
        );
        object_catalog::invalidate();
        assert!(object_catalog::cached("p", "other").is_none());
        object_catalog::invalidate();
    }

    #[test]
    fn default_and_invalidated_state_never_holds_a_snapshot() {
        let mut scan = ScanState::default();
        assert!(scan.data.is_none());
        assert!(!scan.loading);
        assert!(scan.error.is_none());
        assert!(!scan.unavailable);
        assert!(scan.identity.is_none());
        scan.data = Some(SchemaScanRecord {
            findings: vec![finding()],
            tables_examined: 1,
            rows_examined: 1,
            truncated: false,
        });
        scan.loading = true;
        let generation = scan.generation;
        invalidate(&mut scan);
        scan.unavailable = true;
        invalidate(&mut scan);
        assert!(scan.data.is_none());
        assert!(!scan.loading);
        assert!(!scan.unavailable);
        assert!(scan.identity.is_none());
        assert!(scan.generation > generation);
    }

    #[test]
    fn request_without_an_explicit_intent_or_context_cannot_start() {
        let mut s = State::default();
        let generation = s.overview.scan.generation;
        // No profile/database context and no button intent: nothing may run.
        assert!(scan_identity(&s).is_none());
        request(&mut s, ScanIntent::from_user_action());
        assert!(!s.overview.scan.loading);
        assert_eq!(s.overview.scan.generation, generation);
    }

    #[test]
    fn stale_completion_cannot_install_results() {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        s.overview.scan.identity = scan_identity(&s);
        s.overview.scan.loading = true;
        let identity = scan_identity(&s).unwrap();
        let stale = s.overview.scan.generation.wrapping_add(1);
        complete(
            &mut s,
            identity,
            stale,
            Ok(SchemaScanRecord {
                findings: vec![],
                tables_examined: 1,
                rows_examined: 1,
                truncated: false,
            }),
        );
        assert!(s.overview.scan.data.is_none());
        assert!(s.overview.scan.loading);
    }

    #[test]
    fn invalidate_cancels_an_in_flight_scan() {
        let mut scan = ScanState::default();
        let flag = Arc::new(AtomicBool::new(false));
        scan.cancellation = Some(Arc::clone(&flag));
        scan.loading = true;
        scan.identity = Some(("profile-a".into(), "tenant_a".into()));

        invalidate(&mut scan);

        assert!(
            flag.load(Ordering::Acquire),
            "a context change must stop the worker's bounded scan"
        );
        assert!(scan.cancellation.is_none());
        assert!(!scan.loading);
        assert!(scan.identity.is_none());
    }

    #[test]
    fn cancelled_partial_scan_installs_its_bounded_result() {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        let identity = scan_identity(&s).unwrap();
        let generation = next_generation(&mut s.overview.scan.generation);
        s.overview.scan.identity = Some(identity.clone());
        s.overview.scan.loading = true;
        let flag = Arc::new(AtomicBool::new(false));
        s.overview.scan.cancellation = Some(Arc::clone(&flag));

        complete(
            &mut s,
            identity,
            generation,
            Ok(SchemaScanRecord {
                findings: vec![finding()],
                tables_examined: 3,
                rows_examined: 9,
                truncated: true,
            }),
        );

        assert!(
            s.overview
                .scan
                .data
                .as_ref()
                .is_some_and(|data| data.truncated && data.findings.len() == 1),
            "the bounded partial record must still be installed"
        );
        assert!(!s.overview.scan.loading);
        assert!(s.overview.scan.error.is_none());
        assert!(s.overview.scan.cancellation.is_none());
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn missing_engine_marks_the_scan_unavailable_instead_of_no_op() {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        assert!(s.engine.is_none(), "the fixture has no engine");
        request(&mut s, ScanIntent::from_user_action());
        assert!(s.overview.scan.unavailable);
        assert!(!s.overview.scan.loading);
        assert_eq!(
            s.overview.scan.error.as_deref(),
            Some(scan_unavailable_message())
        );
        assert!(s.overview.scan.error.as_deref().unwrap().contains("retry"));
    }

    #[test]
    fn scan_errors_map_to_distinct_redacted_messages() {
        let errors = [
            ExplorerError::OperationTimedOut,
            ExplorerError::Connection,
            ExplorerError::Explorer,
            ExplorerError::ReadOnly,
            ExplorerError::QueryDecode,
            ExplorerError::Persistence,
            ExplorerError::InvalidProfile,
        ];
        let mut messages = std::collections::HashSet::new();
        for error in errors {
            let message = scan_error_message(&error);
            assert!(
                messages.insert(message.clone()),
                "each error has distinct copy"
            );
            assert!(!message.contains("SELECT"));
            assert!(!message.contains("password"));
            assert!(!message.contains("secret"));
        }
    }

    #[test]
    fn copy_suggestion_is_the_exact_sql_text() {
        let mut with_sql = finding();
        with_sql.suggested_sql = Some("ALTER TABLE `events` DROP INDEX `ix_old`;".into());
        assert_eq!(
            suggestion_text(&with_sql),
            Some("ALTER TABLE `events` DROP INDEX `ix_old`;")
        );
        assert_eq!(suggestion_text(&finding()), None);
    }

    fn trigger(name: &str) -> TriggerRecord {
        TriggerRecord {
            name: name.into(),
            event: "BEFORE".into(),
            timing: "INSERT".into(),
            orientation: "ROW".into(),
            source: "SET NEW.x = 1".into(),
            source_truncated: false,
        }
    }

    #[test]
    fn trigger_default_state_has_no_data_and_never_fetches_automatically() {
        let mut s = State::default();
        assert!(s.overview.triggers.data.is_none());
        assert!(!s.overview.triggers.loading);
        assert!(s.overview.triggers.identity.is_none());
        let generation = s.overview.triggers.generation;
        // No intent token can be built from a lifecycle path; a bare context
        // change leaves the trigger state completely untouched.
        invalidate_triggers(&mut s.overview.triggers);
        assert_eq!(s.overview.triggers.generation, generation.wrapping_add(1));
        assert!(s.overview.triggers.data.is_none());
    }

    #[test]
    fn trigger_request_without_engine_sets_unavailable_not_a_silent_no_op() {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        s.table = Some("events".into());
        assert!(s.engine.is_none());
        request_triggers(&mut s, TriggerIntent::from_user_action());
        assert!(s.overview.triggers.unavailable);
        assert!(!s.overview.triggers.loading);
        assert_eq!(
            s.overview.triggers.error.as_deref(),
            Some(TRIGGERS_UNAVAILABLE)
        );
        assert_eq!(
            s.overview.triggers.identity,
            Some(("profile-a".into(), "tenant_a".into(), "events".into()))
        );
    }

    #[test]
    fn target_request_opens_overview_and_records_explicit_identity() {
        let mut s = State::default();
        s.route = Route::Browse;
        request_triggers_for_target(
            &mut s,
            TriggerIntent::from_user_action(),
            "profile-a".into(),
            "tenant_b".into(),
            "events".into(),
        );
        assert_eq!(s.route, Route::Overview);
        assert_eq!(
            s.overview.triggers.identity,
            Some(("profile-a".into(), "tenant_b".into(), "events".into()))
        );
    }

    #[test]
    fn stale_trigger_completion_cannot_install_results() {
        let mut s = State::default();
        let identity = ("profile-a".into(), "tenant_a".into(), "events".into());
        s.overview.triggers.identity = Some(identity.clone());
        s.overview.triggers.loading = true;
        let stale = s.overview.triggers.generation.wrapping_add(1);
        complete_triggers(
            &mut s,
            identity,
            stale,
            Ok(vec![trigger("trg_after_update")]),
        );
        assert!(s.overview.triggers.data.is_none());
        assert!(s.overview.triggers.loading);
    }

    #[test]
    fn current_trigger_completion_installs_data_and_clears_loading() {
        let mut s = State::default();
        let identity = ("profile-a".into(), "tenant_a".into(), "events".into());
        s.overview.triggers.identity = Some(identity.clone());
        s.overview.triggers.loading = true;
        let generation = s.overview.triggers.generation;
        complete_triggers(
            &mut s,
            identity,
            generation,
            Ok(vec![trigger("trg_after_update")]),
        );
        assert!(!s.overview.triggers.loading);
        assert_eq!(s.overview.triggers.data.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            s.overview.triggers.data.as_ref().unwrap()[0].name,
            "trg_after_update"
        );
    }

    #[test]
    fn context_change_cancels_an_in_flight_trigger_read() {
        let mut owner = State::default();
        let state = &mut owner.overview.triggers;
        let flag = Arc::new(AtomicBool::new(false));
        state.cancellation = Some(Arc::clone(&flag));
        state.loading = true;
        state.data = Some(vec![trigger("old")]);
        invalidate_triggers(state);
        assert!(flag.load(Ordering::Acquire));
        assert!(state.cancellation.is_none());
        assert!(!state.loading);
        assert!(state.data.is_none());
    }

    #[test]
    fn scan_guards_and_context_mismatch_settle_without_installing_data() {
        let mut s = State {
            profile: Some("profile-a".into()),
            database: Some("tenant_a".into()),
            ..State::default()
        };
        s.overview.scan.loading = true;
        let generation = s.overview.scan.generation;
        request(&mut s, ScanIntent::from_user_action());
        assert_eq!(s.overview.scan.generation, generation);
        assert!(s.overview.scan.loading);

        s.overview.scan.loading = false;
        let identity = scan_identity(&s).unwrap();
        s.overview.scan.identity = Some(identity.clone());
        s.database = Some("tenant_b".into());
        complete(
            &mut s,
            identity,
            generation,
            Ok(SchemaScanRecord {
                findings: vec![],
                tables_examined: 1,
                rows_examined: 1,
                truncated: false,
            }),
        );
        assert!(!s.overview.scan.loading);
        assert!(s.overview.scan.data.is_none());

        s.database = Some("tenant_a".into());
        let identity = scan_identity(&s).unwrap();
        s.overview.scan.identity = Some(identity.clone());
        complete(
            &mut s,
            identity,
            generation,
            Err(ExplorerError::QueryDecode),
        );
        assert!(s.overview.scan.error.is_some());
        assert!(s.overview.scan.data.is_none());
    }

    #[test]
    fn trigger_guards_and_error_copy_cover_the_remaining_branches() {
        let mut s = State {
            profile: Some("profile-a".into()),
            database: Some("tenant_a".into()),
            table: Some("events".into()),
            ..State::default()
        };
        request_triggers(&mut s, TriggerIntent::from_user_action());
        assert!(s.overview.triggers.error.is_some());

        let generation = s.overview.triggers.generation;
        s.overview.triggers.loading = true;
        request_triggers_for_target(
            &mut s,
            TriggerIntent::from_user_action(),
            "profile-a".into(),
            "tenant_a".into(),
            "events".into(),
        );
        assert_eq!(s.overview.triggers.generation, generation);

        s.overview.triggers.loading = false;
        let identity = trigger_identity(&s).unwrap();
        s.overview.triggers.identity = Some(identity.clone());
        complete_triggers(
            &mut s,
            identity,
            generation,
            Err(ExplorerError::Persistence),
        );
        assert_eq!(
            s.overview.triggers.error.as_deref(),
            Some("Application state could not be read. Try again.")
        );
    }

    #[test]
    fn explicit_requests_dispatch_through_an_installed_worker_handle() {
        use my_dbms_ffi::ExplorerEngine;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn sink_view(_: &State, _: &mut rune::Cx<State>) -> rune::El {
            rune::text("schema worker sink")
        }

        let dir = std::env::temp_dir().join(format!(
            "mydbms-rune-schema-worker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let engine = ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("local application state opens");
        let sink = rune::App::new(rune::AppSpec::new(
            "schema worker sink",
            (100.0, 100.0),
            State::default,
            sink_view,
        ));
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));

        let mut s = State {
            profile: Some("missing-profile".into()),
            database: Some("missing-database".into()),
            table: Some("missing_table".into()),
            engine: Some(Arc::clone(&engine)),
            ..State::default()
        };
        request(&mut s, ScanIntent::from_user_action());
        assert!(s.overview.scan.loading);
        assert!(s.overview.scan.cancellation.is_some());

        s.overview.triggers.loading = false;
        request_triggers(&mut s, TriggerIntent::from_user_action());
        assert!(s.overview.triggers.loading);
        assert!(s.overview.triggers.cancellation.is_some());

        std::thread::sleep(std::time::Duration::from_millis(50));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn trigger_errors_map_to_distinct_redacted_messages() {
        let errors = [
            ExplorerError::OperationTimedOut,
            ExplorerError::Connection,
            ExplorerError::ReadOnly,
            ExplorerError::ProfileNotFound,
            ExplorerError::QueryDecode,
            ExplorerError::Explorer,
        ];
        let mut messages = std::collections::HashSet::new();
        for error in errors {
            let message = trigger_error_message(&error);
            assert!(messages.insert(message), "each error has distinct copy");
            assert!(!message.contains("SET NEW"));
            assert!(!message.contains("password"));
            assert!(!message.contains("secret"));
        }
    }
}
