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
}

pub(crate) fn select_right(s: &mut State, database: String) {
    if s.compare.loading || !s.databases.contains(&database) {
        return;
    }
    s.compare.right = Some(database);
    s.compare.result = None;
    s.compare.error = None;
}

/// Opens the explicit comparison sheet from a user action only.
pub(crate) fn open(s: &mut State, _intent: CompareIntent) {
    let _ = next_generation(&mut s.compare.generation);
    s.compare.left = s.database.clone();
    s.compare.right = None;
    s.compare.result = None;
    s.compare.error = None;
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

/// Drops every in-memory comparison artifact when the connection context moves.
pub(crate) fn invalidate(s: &mut State) {
    if s.compare.loading {
        if let Some(token) = s.compare.cancellation.take() {
            token.cancel();
        }
    }
    s.compare.result = None;
    s.compare.error = None;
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
    let token = CompareCancellation::new();
    s.compare.cancellation = Some(token.clone());
    s.compare.loading = true;
    s.compare.error = None;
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
        handle.update(move |s, _| complete(s, identity, generation, result));
    });
}

pub(crate) fn complete(
    s: &mut State,
    identity: CompareIdentity,
    generation: u64,
    result: Result<DatabaseComparison, ExplorerError>,
) {
    if s.compare.generation != generation || s.compare.identity.as_ref() != Some(&identity) {
        return;
    }
    s.compare.loading = false;
    s.compare.cancellation = None;
    match result {
        Ok(data) => s.compare.result = Some(data),
        Err(_) => {
            s.compare.error = Some(
                "The comparison could not be completed. Check the connection and try again.".into(),
            );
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
        complete(&mut s, identity, stale, Ok(DatabaseComparison::default()));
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
}
