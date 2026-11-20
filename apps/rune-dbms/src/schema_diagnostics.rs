//! State and worker dispatch for the explicit schema diagnostics scan.
//!
//! The scan is never started by a lifecycle hook: [`request`] takes an intent
//! token that only the user-facing button constructs. No result is persisted;
//! the snapshot lives in memory and is dropped on a profile/database change.

use crate::*;
use my_dbms_ffi::{ExplorerError, SchemaFindingRecord, SchemaScanRecord};

/// In-memory state of one explicit scan. Bounded by the engine's finding cap.
#[derive(Default)]
pub(crate) struct ScanState {
    pub data: Option<SchemaScanRecord>,
    pub loading: bool,
    pub error: Option<String>,
    pub generation: u64,
    /// Profile and database the snapshot (or in-flight request) belongs to.
    pub identity: Option<(String, String)>,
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
    scan.data = None;
    scan.error = None;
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
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    let generation = next_generation(&mut s.overview.scan.generation);
    s.overview.scan.loading = true;
    s.overview.scan.error = None;
    s.overview.scan.data = None;
    s.overview.scan.identity = Some(identity.clone());
    std::thread::spawn(move || {
        let result = engine.scan_schema(profile, database);
        handle.update(move |s, _| complete(s, identity, generation, result));
    });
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
    match result {
        Ok(data) => s.overview.scan.data = Some(data),
        Err(_) => {
            s.overview.scan.error =
                Some("The schema scan could not be completed. Try Scan schema again.".into());
        }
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
        assert!(scan.data.is_none());
        assert!(!scan.loading);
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
