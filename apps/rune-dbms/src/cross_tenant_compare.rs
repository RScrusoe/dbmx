//! State and worker dispatch for the explicit cross-database comparison.
//!
//! No lifecycle or background path can start a comparison: [`request`] accepts
//! a private intent token that only the user-facing button constructs. Both
//! databases are chosen from the current profile's bounded catalog, and the
//! engine resolves them through one profile explorer. The result lives only in
//! memory and is discarded on any connection-context change.

use crate::*;
use my_dbms_ffi::cross_tenant_compare::{
    CompareCancellation, DatabaseComparison, DEFAULT_COMPARE_PAGE_SIZE,
};
use my_dbms_ffi::ExplorerError;

/// Identity of one in-flight or completed comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompareIdentity {
    pub profile: String,
    pub left: String,
    pub right: String,
    pub table: Option<String>,
}

#[derive(Default)]
pub(crate) struct CompareState {
    pub left: Option<String>,
    pub right: Option<String>,
    pub result: Option<DatabaseComparison>,
    pub loading: bool,
    pub error: Option<String>,
    /// Set when the user's Cancel reached a request that finished afterwards.
    /// The bounded partial result is kept and labelled instead of discarded.
    pub cancelled: bool,
    pub generation: u64,
    pub identity: Option<CompareIdentity>,
    pub cancellation: Option<CompareCancellation>,
}

/// Explicit user intent. The private field means no automatic path can build it.
pub(crate) struct CompareIntent(());

impl CompareIntent {
    pub(crate) fn from_user_action() -> Self {
        Self(())
    }
}

/// How cancellation reaches the engine's two comparison phases. The FFI token
/// reaches row reads only, so a structure read cannot be stopped mid-flight;
/// completion labels its bounded partial result cancelled instead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StructureCancellationMode {
    CompletionOnly,
}

pub(crate) fn structure_cancellation_mode() -> StructureCancellationMode {
    StructureCancellationMode::CompletionOnly
}

/// Redacted, action-specific copy for one stable engine error. No server text,
/// SQL, identifier, endpoint, or credential can reach this mapping.
pub(crate) fn compare_error_message(error: &ExplorerError) -> &'static str {
    match error {
        ExplorerError::OperationTimedOut => {
            "The comparison timed out. Narrow the selection and retry."
        }
        ExplorerError::Connection
        | ExplorerError::ProfileNotFound
        | ExplorerError::Initialization => {
            "Connection unavailable — check the connection and retry."
        }
        ExplorerError::Explorer => {
            "A table or database in the selection was not found, or its metadata could not be read. Recheck the selection and retry."
        }
        ExplorerError::InvalidQuery
        | ExplorerError::ReadOnly
        | ExplorerError::InvalidCellUpdate
        | ExplorerError::InvalidRowDelete
        | ExplorerError::RowCountMismatch => {
            "This comparison is not supported by the active connection policy."
        }
        ExplorerError::QueryDecode => {
            "Comparison metadata could not be decoded. Retry the comparison."
        }
        ExplorerError::Persistence | ExplorerError::InvalidConnectionTimeout => {
            "Local application state could not be read. Retry the comparison."
        }
        ExplorerError::InvalidProfile => {
            "The connection profile is invalid. Choose a valid profile and retry."
        }
    }
}

/// Both databases must come from the current profile's bounded catalog. The
/// two names must differ; the table is optional because structure comparison
/// does not need one.
pub(crate) fn selection_identity(s: &State) -> Option<CompareIdentity> {
    let profile = s.profile.clone()?;
    let left = s.compare.left.clone()?;
    let right = s.compare.right.clone()?;
    if left == right || !s.databases.contains(&left) || !s.databases.contains(&right) {
        return None;
    }
    Some(CompareIdentity {
        profile,
        left,
        right,
        table: s.table.clone(),
    })
}

pub(crate) fn select_left(s: &mut State, database: String) {
    if s.compare.loading || !s.databases.contains(&database) {
        return;
    }
    s.compare.left = Some(database);
    s.compare.result = None;
    s.compare.error = None;
    s.compare.cancelled = false;
}

pub(crate) fn select_right(s: &mut State, database: String) {
    if s.compare.loading || !s.databases.contains(&database) {
        return;
    }
    s.compare.right = Some(database);
    s.compare.result = None;
    s.compare.error = None;
    s.compare.cancelled = false;
}

/// Opens the explicit comparison sheet from a user action only.
pub(crate) fn open(s: &mut State, _intent: CompareIntent) {
    let _ = next_generation(&mut s.compare.generation);
    s.compare.left = s.database.clone();
    s.compare.right = None;
    s.compare.result = None;
    s.compare.error = None;
    s.compare.cancelled = false;
    s.compare.loading = false;
    s.compare.identity = None;
    s.compare.cancellation = None;
    s.compare_left_filter.replace_text(String::new());
    s.compare_right_filter.replace_text(String::new());
    s.compare_open = true;
}

pub(crate) fn close(s: &mut State) {
    if s.compare.loading {
        cancel(s);
    }
    s.compare_open = false;
}

pub(crate) fn cancel(s: &mut State) {
    if let Some(token) = s.compare.cancellation.take() {
        token.cancel();
    }
    let _ = next_generation(&mut s.compare.generation);
    s.compare.loading = false;
    s.compare.identity = None;
}

/// User's Cancel during an in-flight comparison. The generation and identity
/// stay live so the worker's bounded result can be installed and labelled
/// cancelled instead of being silently discarded when it arrives.
pub(crate) fn request_cancel(s: &mut State) {
    if let Some(token) = s.compare.cancellation.as_ref() {
        token.cancel();
    }
    s.compare.cancelled = true;
    s.compare.loading = false;
    s.compare.error = None;
}

/// Drops every in-memory comparison artifact when the connection context moves.
pub(crate) fn invalidate(s: &mut State) {
    if s.compare.loading {
        if let Some(token) = s.compare.cancellation.take() {
            token.cancel();
        }
    }
    s.compare.result = None;
    s.compare.error = None;
    s.compare.cancelled = false;
    s.compare.loading = false;
    s.compare.identity = None;
    let _ = next_generation(&mut s.compare.generation);
}

/// Starts one bounded comparison on a worker. No other caller can reach this
/// without constructing [`CompareIntent`] from a user action.
pub(crate) fn request(s: &mut State, _intent: CompareIntent) {
    if s.compare.loading || !s.compare_open {
        return;
    }
    let Some(identity) = selection_identity(s) else {
        return;
    };
    let (Some(engine), Some(handle)) = (
        s.engine.clone(),
        ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())),
    ) else {
        return;
    };
    let generation = next_generation(&mut s.compare.generation);
    let mode = structure_cancellation_mode();
    let token = CompareCancellation::new();
    s.compare.cancellation = Some(token.clone());
    s.compare.loading = true;
    s.compare.error = None;
    s.compare.cancelled = false;
    s.compare.result = None;
    s.compare.identity = Some(identity.clone());
    std::thread::spawn(move || {
        let result = engine.compare_databases(
            identity.profile.clone(),
            identity.left.clone(),
            identity.right.clone(),
            identity.table.clone(),
            DEFAULT_COMPARE_PAGE_SIZE,
            &token,
        );
        handle.update(move |s, _| {
            complete_with_cancellation(s, identity, generation, result, token, mode)
        });
    });
}

fn complete_with_cancellation(
    s: &mut State,
    identity: CompareIdentity,
    generation: u64,
    result: Result<DatabaseComparison, ExplorerError>,
    cancellation: CompareCancellation,
    mode: StructureCancellationMode,
) {
    if s.compare.generation != generation || s.compare.identity.as_ref() != Some(&identity) {
        return;
    }
    let cancelled = cancellation.is_cancelled();
    s.compare.loading = false;
    s.compare.cancellation = None;
    s.compare.cancelled = cancelled;
    if cancelled {
        s.compare.error = None;
    }
    match result {
        Ok(mut data) => {
            if cancelled {
                // In `CompletionOnly` mode the engine could not stop the
                // structure read, so label its bounded partial result here.
                match mode {
                    StructureCancellationMode::CompletionOnly => {
                        data.structure.cancelled = true;
                    }
                }
                if let Some(rows) = data.rows.as_mut() {
                    rows.cancelled = true;
                }
            }
            s.compare.result = Some(data);
        }
        Err(error) => {
            if !cancelled {
                s.compare.error = Some(compare_error_message(&error).into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        s.table = Some("events".into());
        s.databases = vec!["tenant_a".into(), "tenant_b".into()];
        s
    }

    #[test]
    fn overview_compare_default_state_and_explicit_open() {
        let mut s = State::default();
        assert!(s.compare.result.is_none());
        assert!(!s.compare.loading);
        assert!(!s.compare_open);
        open(&mut s, CompareIntent::from_user_action());
        assert!(s.compare_open);
        assert_eq!(s.compare.left.as_deref(), s.database.as_deref());
        assert!(s.compare.right.is_none());
        close(&mut s);
        assert!(!s.compare_open);
    }

    #[test]
    fn overview_compare_selection_is_same_profile_only() {
        let mut s = state();
        assert!(selection_identity(&s).is_none());
        open(&mut s, CompareIntent::from_user_action());
        select_right(&mut s, "tenant_b".into());
        let identity = selection_identity(&s).unwrap();
        assert_eq!(identity.profile, "profile-a");
        assert_eq!(identity.left, "tenant_a");
        assert_eq!(identity.right, "tenant_b");
        assert_eq!(identity.table.as_deref(), Some("events"));
        select_right(&mut s, "tenant_a".into());
        assert!(
            selection_identity(&s).is_none(),
            "identical databases rejected"
        );
        select_right(&mut s, "other_profile_db".into());
        assert!(
            selection_identity(&s).is_none(),
            "catalog outside the current profile rejected"
        );
    }

    #[test]
    fn overview_compare_cancel_and_stale_completion_cannot_install_results() {
        let mut s = state();
        open(&mut s, CompareIntent::from_user_action());
        select_right(&mut s, "tenant_b".into());
        let identity = selection_identity(&s).unwrap();
        s.compare.identity = Some(identity.clone());
        let generation = s.compare.generation;
        s.compare.loading = true;
        s.compare.identity = Some(identity.clone());
        let token = CompareCancellation::new();
        s.compare.cancellation = Some(token.clone());
        cancel(&mut s);
        assert!(token.is_cancelled());
        assert!(!s.compare.loading);
        assert!(s.compare.cancellation.is_none());
        assert!(s.compare.generation > generation);

        let stale = s.compare.generation + 1;
        complete_with_cancellation(
            &mut s,
            identity,
            stale,
            Ok(DatabaseComparison::default()),
            CompareCancellation::new(),
            structure_cancellation_mode(),
        );
        assert!(s.compare.result.is_none());
    }

    #[test]
    fn overview_compare_invalidate_drops_all_in_memory_state() {
        let mut s = state();
        s.compare.result = Some(DatabaseComparison::default());
        s.compare.error = Some("old error".into());
        invalidate(&mut s);
        assert!(s.compare.result.is_none());
        assert!(s.compare.error.is_none());
        assert!(s.compare.identity.is_none());
        assert!(!s.compare.loading);
    }

    #[test]
    fn engine_errors_map_to_distinct_redacted_messages() {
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
            let message = compare_error_message(&error);
            assert!(messages.insert(message), "each error has distinct copy");
            assert!(!message.contains("SELECT"));
            assert!(!message.contains("password"));
            assert!(!message.contains("secret"));
            assert!(!message.contains("host="));
        }
    }

    fn comparison() -> DatabaseComparison {
        DatabaseComparison {
            structure: Default::default(),
            rows: Some(Default::default()),
        }
    }

    #[test]
    fn cancelling_marks_the_completed_result_instead_of_discarding_it() {
        let mut s = state();
        open(&mut s, CompareIntent::from_user_action());
        select_right(&mut s, "tenant_b".into());
        let identity = selection_identity(&s).unwrap();
        s.compare.identity = Some(identity.clone());
        let generation = s.compare.generation;
        let token = CompareCancellation::new();
        s.compare.cancellation = Some(token.clone());
        s.compare.loading = true;
        request_cancel(&mut s);
        assert!(token.is_cancelled());
        assert!(!s.compare.loading);
        assert!(s.compare.cancelled);
        assert_eq!(s.compare.generation, generation, "identity stays live");
        complete_with_cancellation(
            &mut s,
            identity,
            generation,
            Ok(comparison()),
            token,
            structure_cancellation_mode(),
        );
        let result = s.compare.result.as_ref().unwrap();
        assert!(result.structure.cancelled);
        assert!(result.rows.as_ref().unwrap().cancelled);
        assert!(s.compare.cancelled);
        assert!(s.compare.error.is_none());
    }

    #[test]
    fn cancelled_failure_shows_cancelled_not_a_generic_error() {
        let mut s = state();
        open(&mut s, CompareIntent::from_user_action());
        select_right(&mut s, "tenant_b".into());
        let identity = selection_identity(&s).unwrap();
        s.compare.identity = Some(identity.clone());
        let generation = s.compare.generation;
        let token = CompareCancellation::new();
        token.cancel();
        complete_with_cancellation(
            &mut s,
            identity,
            generation,
            Err(ExplorerError::OperationTimedOut),
            token,
            structure_cancellation_mode(),
        );
        assert!(s.compare.cancelled);
        assert!(s.compare.error.is_none());
        assert!(s.compare.result.is_none());
    }

    #[test]
    fn failure_without_cancel_installs_the_specific_message() {
        let mut s = state();
        open(&mut s, CompareIntent::from_user_action());
        select_right(&mut s, "tenant_b".into());
        let identity = selection_identity(&s).unwrap();
        s.compare.identity = Some(identity.clone());
        let generation = s.compare.generation;
        complete_with_cancellation(
            &mut s,
            identity,
            generation,
            Err(ExplorerError::Explorer),
            CompareCancellation::new(),
            structure_cancellation_mode(),
        );
        assert_eq!(
            s.compare.error.as_deref(),
            Some(compare_error_message(&ExplorerError::Explorer))
        );
        assert!(!s.compare.cancelled);
    }

    #[test]
    fn current_engine_cannot_cancel_the_structure_read_mid_flight() {
        assert_eq!(
            structure_cancellation_mode(),
            StructureCancellationMode::CompletionOnly
        );
    }
}
