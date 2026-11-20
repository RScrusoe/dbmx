//! State and worker dispatch for the explicit column data-quality profile.
//!
//! The profile is opened only by a user-picked palette action, applies to the
//! current table only, and is refused for D1. Its result is a process-lifetime
//! value held by this state: never placed in the retained page cache, never
//! persisted, and dropped on tab close, context change, or explicit clear.

use crate::*;
use my_dbms_ffi::data_quality::{ColumnDataQualityProfile, DataQualityCancellation};

/// Identity of one in-flight or completed profile, including the owning tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DataQualityIdentity {
    pub tab_id: String,
    pub profile: String,
    pub database: String,
    pub table: String,
    pub column: String,
}

#[derive(Default)]
pub(crate) struct DataQualityState {
    pub open: bool,
    /// Bounded slice of the current table's columns for the picker.
    pub columns: Vec<String>,
    pub selected_column: Option<String>,
    pub column_filter: TextEdit,
    pub result: Option<ColumnDataQualityProfile>,
    pub loading: bool,
    pub error: Option<String>,
    /// Fences worker callbacks and doubles as the F-094 query-run token.
    pub generation: u64,
    pub identity: Option<DataQualityIdentity>,
    pub cancellation: Option<DataQualityCancellation>,
}

/// Explicit user intent. A background path cannot construct it.
pub(crate) struct DataQualityIntent(());

impl DataQualityIntent {
    pub(crate) fn from_user_action() -> Self {
        Self(())
    }
}

/// D1 has no bounded sampling SQL or `KILL QUERY` path: the palette action is a
/// no-op there, with a visible reason, and no worker or SQL is created.
pub(crate) fn current_profile_supports(s: &State) -> bool {
    let Some(id) = s.profile.as_deref() else {
        return false;
    };
    s.profiles
        .iter()
        .find(|profile| profile.id == id)
        .is_some_and(|profile| my_dbms_ffi::data_quality::profile_engine_supports(profile.engine))
}

fn current_identity(s: &State, column: &str) -> Option<DataQualityIdentity> {
    Some(DataQualityIdentity {
        tab_id: crate::complete_table_export_dispatch::active_tab_id(s)?,
        profile: s.profile.clone()?,
        database: s.database.clone()?,
        table: s.table.clone()?,
        column: column.to_owned(),
    })
}

/// Opens the bounded column picker from a user action only.
pub(crate) fn open(s: &mut State, _intent: DataQualityIntent) {
    if !current_profile_supports(s) {
        s.status =
            "Unavailable: column data profiling is supported on MySQL connections only.".into();
        return;
    }
    if s.table.is_none() || s.database.is_none() {
        s.status = "Unavailable: select a table before profiling a column.".into();
        return;
    }
    let _ = next_generation(&mut s.overview.data_quality.generation);
    let columns = s
        .grid
        .column_metadata()
        .into_iter()
        .map(|column| column.name)
        .take(my_dbms_ffi::data_quality::MAX_PROFILE_KEY_COLUMNS)
        .collect::<Vec<_>>();
    s.overview.data_quality.columns = columns;
    s.overview.data_quality.selected_column = None;
    s.overview
        .data_quality
        .column_filter
        .replace_text(String::new());
    s.overview.data_quality.result = None;
    s.overview.data_quality.error = None;
    s.overview.data_quality.loading = false;
    s.overview.data_quality.identity = None;
    s.overview.data_quality.cancellation = None;
    s.overview.data_quality.open = true;
}

pub(crate) fn close(s: &mut State) {
    if s.overview.data_quality.loading {
        cancel(s);
    }
    s.overview.data_quality.open = false;
    clear(s);
}

/// Explicit clear: drops the in-memory snapshot without closing the picker.
pub(crate) fn clear(s: &mut State) {
    if let Some(token) = s.overview.data_quality.cancellation.take() {
        token.cancel();
    }
    let _ = next_generation(&mut s.overview.data_quality.generation);
    s.overview.data_quality.result = None;
    s.overview.data_quality.error = None;
    s.overview.data_quality.loading = false;
    s.overview.data_quality.identity = None;
}

pub(crate) fn cancel(s: &mut State) {
    let identity = s.overview.data_quality.identity.clone();
    if let Some(token) = s.overview.data_quality.cancellation.take() {
        token.cancel();
    }
    let profile = identity.map(|identity| identity.profile);
    let run_token = s.overview.data_quality.generation;
    if let (Some(engine), Some(profile)) = (s.engine.clone(), profile) {
        std::thread::spawn(move || {
            let _ = engine.cancel_data_quality_query(profile, run_token);
        });
    }
    let _ = next_generation(&mut s.overview.data_quality.generation);
    s.overview.data_quality.loading = false;
    s.overview.data_quality.identity = None;
    s.overview.data_quality.result = None;
}

pub(crate) fn select_column(s: &mut State, column: String) {
    if s.overview.data_quality.loading || !s.overview.data_quality.columns.contains(&column) {
        return;
    }
    s.overview.data_quality.selected_column = Some(column);
    s.overview.data_quality.result = None;
    s.overview.data_quality.error = None;
}

/// Drops every in-memory profile artifact when the connection context moves.
pub(crate) fn invalidate(s: &mut State) {
    if s.overview.data_quality.cancellation.is_some() {
        if let Some(token) = s.overview.data_quality.cancellation.take() {
            token.cancel();
        }
    }
    let _ = next_generation(&mut s.overview.data_quality.generation);
    s.overview.data_quality.open = false;
    s.overview.data_quality.columns.clear();
    s.overview.data_quality.selected_column = None;
    s.overview
        .data_quality
        .column_filter
        .replace_text(String::new());
    s.overview.data_quality.result = None;
    s.overview.data_quality.error = None;
    s.overview.data_quality.loading = false;
    s.overview.data_quality.identity = None;
}

/// Runs one profile on a worker. Reachable only through the user-facing action.
pub(crate) fn request(s: &mut State, _intent: DataQualityIntent) {
    if s.overview.data_quality.loading
        || !s.overview.data_quality.open
        || !current_profile_supports(s)
    {
        return;
    }
    let Some(column) = s.overview.data_quality.selected_column.clone() else {
        return;
    };
    let Some(identity) = current_identity(s, &column) else {
        return;
    };
    let (Some(engine), Some(handle)) = (
        s.engine.clone(),
        ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())),
    ) else {
        return;
    };
    let profile_id = identity.profile.clone();
    let database = identity.database.clone();
    let table = identity.table.clone();
    let columns = s.grid.column_metadata();
    let filters = s.browse.filters.clone();
    let generation = next_generation(&mut s.overview.data_quality.generation);
    let token = DataQualityCancellation::new();
    let state = &mut s.overview.data_quality;
    state.cancellation = Some(token.clone());
    state.loading = true;
    state.error = None;
    state.result = None;
    state.identity = Some(identity.clone());

    std::thread::spawn(move || {
        let result = engine.profile_column_data_quality(
            profile_id,
            database,
            table,
            identity.column.clone(),
            &columns,
            &filters,
            generation,
            &token,
        );
        handle.update(move |s, _| complete(s, identity, generation, result));
    });
}

pub(crate) fn complete(
    s: &mut State,
    identity: DataQualityIdentity,
    generation: u64,
    result: Result<ColumnDataQualityProfile, my_dbms_ffi::ExplorerError>,
) {
    let state = &mut s.overview.data_quality;
    if state.generation != generation || state.identity.as_ref() != Some(&identity) {
        return;
    }
    state.loading = false;
    state.cancellation = None;
    state.identity = None;
    match result {
        Ok(data) => state.result = Some(data),
        Err(_) => {
            state.error = Some(
                "The profile could not be completed. Check the connection and try again.".into(),
            )
        }
    }
}

/// Copy payload for one metric's SQL. Copying never executes the statement.
pub(crate) fn metric_sql_text(profile: &ColumnDataQualityProfile, index: usize) -> Option<&str> {
    profile
        .metrics
        .get(index)
        .filter(|metric| metric.available)
        .map(|metric| metric.sql.as_str())
}

/// Copy payload for the bounded sample statement.
pub(crate) fn sample_sql_text(profile: &ColumnDataQualityProfile) -> &str {
    &profile.sample_sql
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::data_quality::{
        ColumnDataQualityProfile, DataQualityMetric, DataQualityMetricKind,
    };

    fn state() -> State {
        let mut s = State::default();
        s.profile = Some("profile-a".into());
        s.database = Some("tenant_a".into());
        s.table = Some("events".into());
        s.profiles.push(ConnectionProfileRecord {
            id: "profile-a".into(),
            name: "Demo".into(),
            host: "db.example.test".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: my_dbms_ffi::ProfileEngine::MySql,
            d1_account_id: None,
        });
        s
    }

    fn profile() -> ColumnDataQualityProfile {
        ColumnDataQualityProfile {
            database: "tenant_a".into(),
            table: "events".into(),
            column: "email".into(),
            exact: true,
            sampled_rows: 12,
            sample_sql: "SELECT `email` AS dq_value FROM `tenant_a`.`events` LIMIT 100000".into(),
            metrics: vec![DataQualityMetric {
                kind: DataQualityMetricKind::NullPercent,
                label: "NULL %".into(),
                value: "0.00%".into(),
                sql: "SELECT COUNT(*) AS dq_rows FROM (SELECT 1) AS dq_sample".into(),
                available: true,
            }],
            cancelled: false,
            truncated: false,
        }
    }

    #[test]
    fn open_requires_an_explicit_intent_and_mysql_current_table() {
        let mut s = State::default();
        assert!(!current_profile_supports(&s));
        open(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.open);

        let mut s = state();
        s.profiles[0].engine = my_dbms_ffi::ProfileEngine::D1;
        open(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.open);
        assert!(s.status.contains("MySQL"));
    }

    #[test]
    fn selection_is_limited_to_the_current_tables_columns() {
        let mut s = state();
        s.overview.data_quality.open = true;
        s.overview.data_quality.columns = vec!["id".into(), "email".into()];
        select_column(&mut s, "email".into());
        assert_eq!(
            s.overview.data_quality.selected_column.as_deref(),
            Some("email")
        );
        select_column(&mut s, "other_table_column".into());
        assert_eq!(
            s.overview.data_quality.selected_column.as_deref(),
            Some("email")
        );
    }

    #[test]
    fn cancel_and_clear_drop_results_and_bump_generation() {
        let mut s = state();
        let state = &mut s.overview.data_quality;
        state.result = Some(profile());
        state.loading = true;
        let token = DataQualityCancellation::new();
        state.cancellation = Some(token.clone());
        let generation = state.generation;
        cancel(&mut s);
        assert!(token.is_cancelled());
        assert!(s.overview.data_quality.result.is_none());
        assert!(!s.overview.data_quality.loading);
        assert!(s.overview.data_quality.generation > generation);

        s.overview.data_quality.result = Some(profile());
        clear(&mut s);
        assert!(s.overview.data_quality.result.is_none());
        assert!(s.overview.data_quality.identity.is_none());
    }

    #[test]
    fn stale_completion_cannot_install_a_result() {
        let mut s = state();
        let identity = DataQualityIdentity {
            tab_id: "tab-a".into(),
            profile: "profile-a".into(),
            database: "tenant_a".into(),
            table: "events".into(),
            column: "email".into(),
        };
        s.overview.data_quality.identity = Some(identity.clone());
        s.overview.data_quality.loading = true;
        let stale = s.overview.data_quality.generation.wrapping_add(1);
        complete(&mut s, identity, stale, Ok(profile()));
        assert!(s.overview.data_quality.result.is_none());
        assert!(s.overview.data_quality.loading);
    }

    #[test]
    fn invalidate_drops_every_in_memory_artifact() {
        let mut s = state();
        let state = &mut s.overview.data_quality;
        state.open = true;
        state.result = Some(profile());
        state.error = Some("old".into());
        state.loading = true;
        state.columns.push("id".into());
        state.selected_column = Some("id".into());
        invalidate(&mut s);
        let state = &s.overview.data_quality;
        assert!(!state.open);
        assert!(state.result.is_none());
        assert!(state.error.is_none());
        assert!(!state.loading);
        assert!(state.columns.is_empty());
        assert!(state.selected_column.is_none());
        assert!(state.identity.is_none());
    }

    #[test]
    fn copy_payloads_are_the_exact_sql_text() {
        let profile = profile();
        assert_eq!(sample_sql_text(&profile), profile.sample_sql.as_str());
        assert_eq!(
            metric_sql_text(&profile, 0),
            Some(profile.metrics[0].sql.as_str())
        );
        assert_eq!(metric_sql_text(&profile, 1), None);
    }
}
