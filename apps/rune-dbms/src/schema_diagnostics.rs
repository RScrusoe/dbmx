//! State and worker dispatch for the explicit schema diagnostics scan.
//!
//! The scan is never started by a lifecycle hook: [`request`] takes an intent
//! token that only the user-facing button constructs. No result is persisted;
//! the snapshot lives in memory and is dropped on a profile/database change.

use crate::overview::cross_tenant_compare::compare_error_message;
use crate::*;
use my_dbms_ffi::{ExplorerError, SchemaFindingRecord, SchemaScanRecord};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const SCAN_UNAVAILABLE: &str =
    "Schema scan is unavailable — the engine is not ready. Reconnect, then retry.";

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
}
