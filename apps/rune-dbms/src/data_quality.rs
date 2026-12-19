//! State and worker dispatch for the explicit column data-quality profile.
//!
//! The profile is opened only by a user-picked palette action, applies to the
//! current table only, and is refused for D1. Its result is a process-lifetime
//! value held by this state: never placed in the retained page cache, never
//! persisted, and dropped on tab close, context change, or explicit clear.

use crate::*;
use my_dbms_ffi::data_quality::{
    ColumnDataQualityProfile, DataQualityCancellation, ForeignKeyDescription, OrphanForeignKeyCount,
};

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
    /// F-085 cached single-column FK relations for the current table.
    pub orphan_relations: Vec<ForeignKeyDescription>,
    /// Process-lifetime orphan counts; never cached or persisted.
    pub orphan_result: Option<Vec<OrphanForeignKeyCount>>,
    pub orphan_loading: bool,
    pub orphan_generation: u64,
    pub orphan_identity: Option<DataQualityIdentity>,
    pub orphan_cancellation: Option<DataQualityCancellation>,
    pub orphan_error: Option<String>,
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

/// Reads only the F-085 in-memory FK tier for the current table. No catalog
/// fetch and no durable write; unavailable metadata simply yields no relations.
fn load_orphan_relations(s: &mut State) {
    let (Some(engine), Some(profile), Some(database), Some(table)) = (
        s.engine.clone(),
        s.profile.clone(),
        s.database.clone(),
        s.table.clone(),
    ) else {
        s.overview.data_quality.orphan_relations.clear();
        return;
    };
    let relations = engine.cached_foreign_keys_for_table(&profile, &database, &table);
    s.overview.data_quality.orphan_relations = relations
        .into_iter()
        .filter(|key| my_dbms_ffi::data_quality::eligible_foreign_key(key))
        .collect();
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
    load_orphan_relations(s);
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
    s.overview.data_quality.orphan_result = None;
    s.overview.data_quality.orphan_error = None;
    s.overview.data_quality.orphan_loading = false;
    s.overview.data_quality.orphan_identity = None;
    s.overview.data_quality.orphan_cancellation = None;
    s.overview.data_quality.open = true;
}

pub(crate) fn close(s: &mut State) {
    if s.overview.data_quality.loading {
        cancel(s);
    }
    s.overview.data_quality.open = false;
    clear(s);
}

fn drop_orphan_state(s: &mut State) {
    if let Some(token) = s.overview.data_quality.orphan_cancellation.take() {
        token.cancel();
    }
    let _ = next_generation(&mut s.overview.data_quality.orphan_generation);
    s.overview.data_quality.orphan_result = None;
    s.overview.data_quality.orphan_error = None;
    s.overview.data_quality.orphan_loading = false;
    s.overview.data_quality.orphan_identity = None;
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
    drop_orphan_state(s);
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
    drop_orphan_state(s);
}

pub(crate) fn select_column(s: &mut State, column: String) {
    if s.overview.data_quality.loading || !s.overview.data_quality.columns.contains(&column) {
        return;
    }
    s.overview.data_quality.selected_column = Some(column);
    s.overview.data_quality.result = None;
    s.overview.data_quality.error = None;
    drop_orphan_state(s);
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
    drop_orphan_state(s);
    // Context invalidation drops the cached FK relations too: they belong to
    // the old profile/database/table and are reloaded on the next open.
    s.overview.data_quality.orphan_relations.clear();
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

/// Starts the explicit orphan check on a worker, using only cached FK metadata.
pub(crate) fn request_orphans(s: &mut State, _intent: DataQualityIntent) {
    let state = &s.overview.data_quality;
    if state.orphan_loading
        || !state.open
        || !current_profile_supports(s)
        || state.orphan_relations.is_empty()
    {
        return;
    }
    let Some(column) = state
        .selected_column
        .clone()
        .or_else(|| state.columns.first().cloned())
    else {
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
    let relations = s.overview.data_quality.orphan_relations.clone();
    let generation = next_generation(&mut s.overview.data_quality.orphan_generation);
    let token = DataQualityCancellation::new();
    let state = &mut s.overview.data_quality;
    state.orphan_cancellation = Some(token.clone());
    state.orphan_loading = true;
    state.orphan_error = None;
    state.orphan_result = None;
    state.orphan_identity = Some(identity.clone());

    std::thread::spawn(move || {
        let result = engine.profile_orphan_foreign_keys(
            profile_id,
            database,
            table,
            identity.column.clone(),
            &columns,
            &filters,
            &relations,
            generation,
            &token,
        );
        handle.update(move |s, _| complete_orphans(s, identity, generation, result));
    });
}

pub(crate) fn complete_orphans(
    s: &mut State,
    identity: DataQualityIdentity,
    generation: u64,
    result: Result<Vec<OrphanForeignKeyCount>, my_dbms_ffi::ExplorerError>,
) {
    let state = &mut s.overview.data_quality;
    if state.orphan_generation != generation || state.orphan_identity.as_ref() != Some(&identity) {
        return;
    }
    state.orphan_loading = false;
    state.orphan_cancellation = None;
    state.orphan_identity = None;
    match result {
        Ok(counts) => state.orphan_result = Some(counts),
        Err(_) => state.orphan_error = Some("The orphan check could not be completed.".into()),
    }
}

pub(crate) fn cancel_orphans(s: &mut State) {
    let identity = s.overview.data_quality.orphan_identity.clone();
    if let Some(token) = s.overview.data_quality.orphan_cancellation.take() {
        token.cancel();
    }
    let run_token = s.overview.data_quality.orphan_generation;
    if let (Some(engine), Some(profile)) = (s.engine.clone(), identity.map(|id| id.profile)) {
        std::thread::spawn(move || {
            let _ = engine.cancel_data_quality_query(profile, run_token);
        });
    }
    drop_orphan_state(s);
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

    fn orphan_count() -> OrphanForeignKeyCount {
        OrphanForeignKeyCount {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
            orphans: 3,
            exact: true,
            sampled_rows: 40,
            sql: "SELECT COUNT(*) AS dq_orphans FROM (SELECT 1) AS child".into(),
        }
    }

    #[test]
    fn orphan_check_requires_cached_relations_and_an_open_modal() {
        let mut s = state();
        assert!(s.overview.data_quality.orphan_relations.is_empty());
        request_orphans(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.orphan_loading);
        assert!(s.overview.data_quality.orphan_result.is_none());
    }

    #[test]
    fn stale_orphan_completion_cannot_install_results() {
        let mut s = state();
        let identity = DataQualityIdentity {
            tab_id: "tab-a".into(),
            profile: "profile-a".into(),
            database: "tenant_a".into(),
            table: "events".into(),
            column: "email".into(),
        };
        s.overview.data_quality.orphan_identity = Some(identity.clone());
        s.overview.data_quality.orphan_loading = true;
        let stale = s.overview.data_quality.orphan_generation.wrapping_add(1);
        complete_orphans(&mut s, identity, stale, Ok(vec![orphan_count()]));
        assert!(s.overview.data_quality.orphan_result.is_none());
        assert!(s.overview.data_quality.orphan_loading);
    }

    #[test]
    fn invalidate_and_clear_drop_orphan_results() {
        let mut s = state();
        s.overview.data_quality.orphan_result = Some(vec![orphan_count()]);
        s.overview.data_quality.orphan_loading = true;
        s.overview
            .data_quality
            .orphan_relations
            .push(ForeignKeyDescription {
                column: "customer_id".into(),
                referenced_table: "customers".into(),
                referenced_column: "id".into(),
            });
        clear(&mut s);
        assert!(s.overview.data_quality.orphan_result.is_none());
        assert!(!s.overview.data_quality.orphan_loading);

        s.overview.data_quality.orphan_result = Some(vec![orphan_count()]);
        invalidate(&mut s);
        assert!(s.overview.data_quality.orphan_result.is_none());
        assert!(s.overview.data_quality.orphan_relations.is_empty());
        assert!(s.overview.data_quality.orphan_identity.is_none());
    }

    fn fixture_identity(s: &State, column: &str) -> DataQualityIdentity {
        let tab = s.tabs.as_ref().unwrap().active();
        DataQualityIdentity {
            tab_id: tab.id.clone(),
            profile: s.profile.clone().unwrap(),
            database: s.database.clone().unwrap(),
            table: s.table.clone().unwrap(),
            column: column.to_owned(),
        }
    }

    fn relation() -> ForeignKeyDescription {
        ForeignKeyDescription {
            column: "customer_id".into(),
            referenced_table: "customers".into(),
            referenced_column: "id".into(),
        }
    }

    fn isolated_engine(label: &str) -> (std::path::PathBuf, Arc<ExplorerEngine>) {
        let dir = std::env::temp_dir().join(format!(
            "mydbms-rune-dq-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("isolated engine directory");
        let engine = ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated engine opens");
        (dir, engine)
    }

    #[test]
    fn open_from_a_current_table_resets_every_in_flight_artifact() {
        let mut s = State::default();
        crate::fixture_grid_scene(&mut s);
        let identity = fixture_identity(&s, "event");
        let orphan_identity = identity.clone();
        let state = &mut s.overview.data_quality;
        state.identity = Some(identity);
        state.result = Some(profile());
        state.error = Some("old error".into());
        state.loading = true;
        state.cancellation = Some(DataQualityCancellation::new());
        state.orphan_result = Some(vec![orphan_count()]);
        state.orphan_error = Some("old orphan error".into());
        state.orphan_loading = true;
        state.orphan_identity = Some(orphan_identity);
        state.orphan_cancellation = Some(DataQualityCancellation::new());

        open(&mut s, DataQualityIntent::from_user_action());

        let state = &s.overview.data_quality;
        assert!(state.open);
        assert_eq!(
            state.columns,
            ["id", "event", "state", "created_at", "payload"]
        );
        assert!(state.selected_column.is_none());
        assert!(state.column_filter.text.is_empty());
        assert!(state.result.is_none());
        assert!(state.error.is_none());
        assert!(!state.loading);
        assert!(state.identity.is_none());
        assert!(state.cancellation.is_none());
        assert!(state.orphan_result.is_none());
        assert!(state.orphan_error.is_none());
        assert!(!state.orphan_loading);
        assert!(state.orphan_identity.is_none());
        assert!(state.orphan_cancellation.is_none());
    }

    #[test]
    fn open_without_a_selected_table_is_refused() {
        let mut s = state();
        s.table = None;
        open(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.open);
        assert!(s.status.contains("select a table"));
    }

    #[test]
    fn open_reads_only_cached_foreign_keys_from_the_engine() {
        let (dir, engine) = isolated_engine("open-relations");
        let mut s = state();
        s.engine = Some(engine);
        s.overview.data_quality.orphan_relations.push(relation());
        open(&mut s, DataQualityIntent::from_user_action());
        assert!(s.overview.data_quality.orphan_relations.is_empty());
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_cancels_an_active_profile_and_drops_orphan_work() {
        let mut s = state();
        let state = &mut s.overview.data_quality;
        state.open = true;
        state.loading = true;
        state.result = Some(profile());
        let token = DataQualityCancellation::new();
        state.cancellation = Some(token.clone());
        let orphan_token = DataQualityCancellation::new();
        state.orphan_cancellation = Some(orphan_token.clone());
        state.orphan_result = Some(vec![orphan_count()]);

        close(&mut s);

        assert!(token.is_cancelled());
        assert!(orphan_token.is_cancelled());
        assert!(!s.overview.data_quality.open);
        assert!(s.overview.data_quality.orphan_result.is_none());
    }

    #[test]
    fn cancel_reaches_the_engine_when_an_identity_is_owned() {
        let (dir, engine) = isolated_engine("cancel");
        let mut s = state();
        s.engine = Some(engine);
        s.overview.data_quality.identity = Some(fixture_identity_for(&s, "email"));
        s.overview.data_quality.loading = true;
        let generation = s.overview.data_quality.generation;
        cancel(&mut s);
        assert!(s.overview.data_quality.generation > generation);
        assert!(!s.overview.data_quality.loading);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fixture_identity_for(s: &State, column: &str) -> DataQualityIdentity {
        DataQualityIdentity {
            tab_id: "tab-a".into(),
            profile: s.profile.clone().unwrap(),
            database: s.database.clone().unwrap(),
            table: s.table.clone().unwrap(),
            column: column.to_owned(),
        }
    }

    #[test]
    fn request_is_inert_until_the_user_has_a_ready_column_and_context() {
        let mut s = state();
        request(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.loading);

        s.overview.data_quality.open = true;
        s.overview.data_quality.loading = true;
        request(&mut s, DataQualityIntent::from_user_action());
        assert!(s.overview.data_quality.loading);

        s.overview.data_quality.loading = false;
        request(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.loading);

        s.overview.data_quality.selected_column = Some("email".into());
        request(&mut s, DataQualityIntent::from_user_action());
        assert!(
            !s.overview.data_quality.loading,
            "a missing tab identity cannot own a worker"
        );
    }

    #[test]
    fn completing_a_profile_installs_success_or_a_redacted_error() {
        let mut s = state();
        let identity = fixture_identity_for(&s, "email");
        let generation = s.overview.data_quality.generation;
        s.overview.data_quality.loading = true;
        s.overview.data_quality.identity = Some(identity.clone());
        complete(&mut s, identity.clone(), generation, Ok(profile()));
        assert!(s.overview.data_quality.result.is_some());
        assert!(!s.overview.data_quality.loading);
        assert!(s.overview.data_quality.cancellation.is_none());

        s.overview.data_quality.result = None;
        s.overview.data_quality.identity = Some(identity.clone());
        complete(
            &mut s,
            identity,
            generation,
            Err(my_dbms_ffi::ExplorerError::Connection),
        );
        assert!(s.overview.data_quality.result.is_none());
        let error = s.overview.data_quality.error.as_deref().unwrap();
        assert_eq!(
            error,
            "The profile could not be completed. Check the connection and try again."
        );
        assert!(!error.contains("secret host"));
    }

    #[test]
    fn orphan_requests_require_an_open_modal_column_and_context() {
        let mut s = state();
        s.overview.data_quality.open = true;
        s.overview.data_quality.orphan_relations.push(relation());
        request_orphans(&mut s, DataQualityIntent::from_user_action());
        assert!(!s.overview.data_quality.orphan_loading);

        let mut s = State::default();
        crate::fixture_grid_scene(&mut s);
        s.overview.data_quality.open = true;
        s.overview.data_quality.orphan_relations.push(relation());
        s.overview.data_quality.selected_column = Some("customer_id".into());
        request_orphans(&mut s, DataQualityIntent::from_user_action());
        assert!(
            !s.overview.data_quality.orphan_loading,
            "no engine and no handle means no worker"
        );
    }

    #[test]
    fn completing_an_orphan_check_installs_counts_or_a_redacted_error() {
        let mut s = state();
        let identity = fixture_identity_for(&s, "customer_id");
        let generation = s.overview.data_quality.orphan_generation;
        s.overview.data_quality.orphan_loading = true;
        s.overview.data_quality.orphan_identity = Some(identity.clone());
        complete_orphans(
            &mut s,
            identity.clone(),
            generation,
            Ok(vec![orphan_count()]),
        );
        assert_eq!(
            s.overview
                .data_quality
                .orphan_result
                .as_ref()
                .unwrap()
                .len(),
            1
        );
        assert!(!s.overview.data_quality.orphan_loading);

        s.overview.data_quality.orphan_result = None;
        s.overview.data_quality.orphan_identity = Some(identity.clone());
        complete_orphans(
            &mut s,
            identity,
            generation,
            Err(my_dbms_ffi::ExplorerError::Connection),
        );
        assert!(s.overview.data_quality.orphan_result.is_none());
        assert_eq!(
            s.overview.data_quality.orphan_error.as_deref(),
            Some("The orphan check could not be completed.")
        );
    }

    #[test]
    fn cancelling_orphans_reaches_the_engine_when_an_identity_is_owned() {
        let (dir, engine) = isolated_engine("cancel-orphans");
        let mut s = state();
        s.engine = Some(engine);
        let orphan_identity = fixture_identity_for(&s, "customer_id");
        let state = &mut s.overview.data_quality;
        state.orphan_identity = Some(orphan_identity);
        state.orphan_loading = true;
        let token = DataQualityCancellation::new();
        state.orphan_cancellation = Some(token.clone());
        cancel_orphans(&mut s);
        assert!(token.is_cancelled());
        assert!(!s.overview.data_quality.orphan_loading);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalidate_cancels_an_active_profile_token() {
        let mut s = state();
        let token = DataQualityCancellation::new();
        s.overview.data_quality.cancellation = Some(token.clone());
        invalidate(&mut s);
        assert!(token.is_cancelled());
        assert!(s.overview.data_quality.cancellation.is_none());
    }

    #[test]
    fn select_column_is_ignored_while_a_profile_is_running() {
        let mut s = state();
        s.overview.data_quality.columns.push("email".into());
        s.overview.data_quality.loading = true;
        select_column(&mut s, "email".into());
        assert!(s.overview.data_quality.selected_column.is_none());
    }

    #[test]
    fn unavailable_metric_sql_is_never_offered_for_copying() {
        let mut profile = profile();
        profile.metrics[0].available = false;
        assert_eq!(metric_sql_text(&profile, 0), None);
        assert_eq!(sample_sql_text(&profile), profile.sample_sql.as_str());
    }

    #[test]
    fn clear_cancels_an_active_token() {
        let mut s = state();
        let token = DataQualityCancellation::new();
        s.overview.data_quality.cancellation = Some(token.clone());
        clear(&mut s);
        assert!(token.is_cancelled());
        assert!(s.overview.data_quality.cancellation.is_none());
    }

    #[test]
    fn profile_and_orphan_requests_spawn_workers_with_a_live_handle() {
        let sink = App::new(AppSpec::new(
            "data quality worker sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        let previous = ACTIVE_HANDLE.with(|handle| {
            let previous = handle.lock().expect("handle lock").clone();
            *handle.lock().expect("handle lock") = Some(sink.handle());
            previous
        });
        let (dir, engine) = isolated_engine("workers");
        let mut s = State::default();
        crate::fixture_grid_scene(&mut s);
        s.engine = Some(engine);
        let state = &mut s.overview.data_quality;
        state.open = true;
        state.selected_column = Some("event".into());
        state.orphan_relations.push(relation());
        request(&mut s, DataQualityIntent::from_user_action());
        assert!(s.overview.data_quality.loading);
        request_orphans(&mut s, DataQualityIntent::from_user_action());
        assert!(s.overview.data_quality.orphan_loading);
        std::thread::sleep(std::time::Duration::from_millis(120));
        ACTIVE_HANDLE.with(|handle| *handle.lock().expect("handle lock") = previous);
        drop(sink);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
