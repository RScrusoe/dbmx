//! Clicked-row table context actions mounted by the Rune sidebar.
use crate::*;
use my_dbms_ffi::{PinnedTableRecord, ProfileEngine, TableBrowsePreferenceRecord};
use rune::{PopupItem, PopupMenu, Tx};

const QUERY_TOP_100_ID: &str = "query-top-100-rows";
const QUERY_TOP_100_TITLE: &str = "Query Top 100 Rows";
const TOP_ROWS_LIMIT: u32 = 100;
/// F4 phase 1: read-only, on-demand trigger viewer for the selected table.
const VIEW_TRIGGERS_ID: &str = "view-triggers";
const VIEW_TRIGGERS_TITLE: &str = "View triggers";

thread_local! {
    /// Engine of the most recently resolved context-menu target on this UI
    /// thread. The sidebar calls `target` immediately before `menu`, so the
    /// menu can hide MySQL-only actions without changing the caller.
    static MENU_ENGINE: std::cell::Cell<Option<ProfileEngine>> =
        const { std::cell::Cell::new(None) };
}

fn profile_engine(state: &State, profile_id: &str) -> Option<ProfileEngine> {
    state
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .map(|profile| profile.engine)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pub profile_id: String,
    pub database: String,
    pub table: String,
    pub tab_id: String,
}

#[derive(Default)]
pub(super) struct HostState {
    pub(super) generation: u64,
    /// F-104: presentation-only grouping toggle. Defaults to flat, lives only
    /// for this process, and is never written to application settings.
    group_by_prefix: bool,
}

pub(super) fn grouping_enabled(state: &State) -> bool {
    state.table_sidebar.group_by_prefix
}

pub(super) fn toggle_grouping(state: &mut State) {
    let enabled = !state.table_sidebar.group_by_prefix;
    state.table_sidebar.group_by_prefix = enabled;
    state.status = if enabled {
        "Table names grouped by prefix".into()
    } else {
        "Flat table list restored".into()
    };
}

pub(super) fn target(state: &State, table: &str) -> Option<Target> {
    let profile_id = state.profile.clone()?;
    MENU_ENGINE.with(|engine| engine.set(profile_engine(state, &profile_id)));
    Some(Target {
        profile_id,
        database: state.database.clone()?,
        table: table.to_owned(),
        tab_id: state.tabs.as_ref().map(|tabs| tabs.active().id.clone())?,
    })
}

pub(super) fn target_current(state: &State, target: &Target, generation: u64) -> bool {
    state.table_sidebar.generation == generation
        && state.profile.as_deref() == Some(target.profile_id.as_str())
        && state.database.as_deref() == Some(target.database.as_str())
        && state.tabs.as_ref().map(|tabs| tabs.active().id.as_str()) == Some(target.tab_id.as_str())
}

pub(super) fn menu() -> PopupMenu {
    let mut menu = PopupMenu::new()
        .item(PopupItem::new("copy-table-name", "Copy Table Name"))
        .item(PopupItem::new(
            "copy-create-table-sql",
            "Copy CREATE TABLE SQL",
        ))
        .item(PopupItem::new(
            "open-without-saved-filters",
            "Open without saved filters",
        ))
        .item(PopupItem::new(
            "forget-saved-filters",
            "Forget saved filters",
        ))
        .item(PopupItem::new("toggle-pin-table", "Pin/Unpin table"))
        .item(PopupItem::new(
            "toggle-table-grouping",
            "Group/Ungroup Table Names",
        ))
        .item(PopupItem::new("export-csv", "Export CSV…"))
        .item(PopupItem::new("export-json", "Export JSON…"))
        .item(PopupItem::new("export-jsonl", "Export JSON Lines…"))
        .item(PopupItem::new("export-sql", "Export SQL INSERTs…"));
    if MENU_ENGINE.with(|engine| engine.get()) != Some(ProfileEngine::D1) {
        menu = menu
            .item(PopupItem::new(VIEW_TRIGGERS_ID, VIEW_TRIGGERS_TITLE))
            .item(PopupItem::new(QUERY_TOP_100_ID, QUERY_TOP_100_TITLE));
    }
    menu
}

/// Builds the exact prefilled statement for "Query Top 100 Rows". Identifiers
/// follow the connector's rules: non-empty, at most 64 bytes, no NUL, with
/// backticks doubled by the shared app quoting helper.
fn top_rows_sql(database: &str, table: &str) -> Option<String> {
    let valid = |value: &str| !value.is_empty() && value.len() <= 64 && !value.contains('\0');
    if !valid(database) || !valid(table) {
        return None;
    }
    Some(format!(
        "SELECT * FROM {}.{} LIMIT {TOP_ROWS_LIMIT}",
        crate::cell_filter_actions::quoted_identifier(database),
        crate::cell_filter_actions::quoted_identifier(table)
    ))
}

pub(super) fn export_format(picked: &str) -> Option<complete_table_export_host::Format> {
    match picked {
        "export-csv" => Some(complete_table_export_host::Format::Csv),
        "export-json" => Some(complete_table_export_host::Format::Json),
        "export-jsonl" => Some(complete_table_export_host::Format::JsonLines),
        "export-sql" => Some(complete_table_export_host::Format::Sql),
        _ => None,
    }
}

/// Clearing saved filters must not erase the durable sort: both live in the
/// same record, so write back the existing sort explicitly.
pub(super) fn cleared_filters_preference(
    existing: Option<&TableBrowsePreferenceRecord>,
) -> TableBrowsePreferenceRecord {
    TableBrowsePreferenceRecord {
        filters: Vec::new(),
        sort: existing.and_then(|preference| preference.sort.clone()),
    }
}

#[cfg(test)]
pub(super) fn empty_saved_preference() -> TableBrowsePreferenceRecord {
    cleared_filters_preference(None)
}

pub(super) fn dispatch(state: &mut State, target: Target, picked: Option<&str>, tx: &mut Tx) {
    match picked {
        Some("copy-table-name") => tx.copy(target.table.clone()),
        Some("copy-create-table-sql") => copy_create_sql(state, target.clone()),
        Some("open-without-saved-filters") => open_without_filters(state, &target),
        Some("forget-saved-filters") => forget_saved_filters(state, target.clone()),
        Some("toggle-pin-table") => toggle_pin(state, &target),
        Some("toggle-table-grouping") => toggle_grouping(state),
        Some(VIEW_TRIGGERS_ID) => {
            if profile_engine(state, &target.profile_id) == Some(ProfileEngine::D1) {
                return;
            }
            crate::overview::schema_diagnostics::request_triggers_for_target(
                state,
                crate::overview::schema_diagnostics::TriggerIntent::from_user_action(),
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
            );
        }
        Some(QUERY_TOP_100_ID) => {
            if profile_engine(state, &target.profile_id) == Some(ProfileEngine::D1) {
                return;
            }
            if let Some(sql) = top_rows_sql(&target.database, &target.table) {
                crate::query::query_view::open_prefilled_sql_in_new_console_tab(state, sql);
            }
        }
        Some(action) if export_format(action).is_some() => {
            complete_table_export_dispatch::open_for_target(
                state,
                complete_table_export_host::ExportContext {
                    profile_id: target.profile_id.clone(),
                    database: target.database.clone(),
                    table: target.table.clone(),
                    estimated_rows: None,
                },
                export_format(action).expect("format was checked"),
                tx,
            );
        }
        _ => {}
    }
    let _ = tx;
}

fn open_without_filters(state: &mut State, target: &Target) {
    if state.profile.as_deref() != Some(target.profile_id.as_str())
        || state.database.as_deref() != Some(target.database.as_str())
        || state.tabs.as_ref().map(|tabs| tabs.active().id.as_str()) != Some(target.tab_id.as_str())
    {
        return;
    }
    state.sidebar_bypass_target = Some((
        target.profile_id.clone(),
        target.database.clone(),
        target.table.clone(),
    ));
    // `choose_table` first retains the outgoing table's browse state. It
    // consumes this one-shot key only when constructing the destination.
    choose_table(state, target.table.clone(), true);
}

fn copy_create_sql(state: &mut State, target: Target) {
    state.table_sidebar.generation = state.table_sidebar.generation.wrapping_add(1);
    let generation = state.table_sidebar.generation;
    let Some(engine) = state.engine.clone() else {
        state.status = "Unavailable: the database engine is not ready.".into();
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.status = "Unavailable: the app is not ready.".into();
        return;
    };
    std::thread::spawn(move || {
        let result = engine.create_table_sql(
            target.profile_id.clone(),
            target.database.clone(),
            target.table.clone(),
        );
        handle.update(move |state, tx| {
            apply_create_sql_result(state, &target, generation, result, tx);
        });
    });
}

pub(super) fn apply_create_sql_result<E>(
    state: &mut State,
    target: &Target,
    generation: u64,
    result: Result<String, E>,
    tx: &mut Tx,
) -> bool {
    if !target_current(state, target, generation) {
        return false;
    }
    match result {
        Ok(sql) => {
            tx.copy(sql);
            state.status = "CREATE TABLE SQL copied".into();
            state.error = None;
        }
        Err(_) => {
            state.status = "Could not copy CREATE TABLE SQL".into();
            state.error = Some(
                "The table definition could not be read. Check the connection and try again."
                    .into(),
            );
        }
    }
    true
}

fn toggle_pin(state: &mut State, target: &Target) {
    state.table_sidebar.generation = state.table_sidebar.generation.wrapping_add(1);
    let generation = state.table_sidebar.generation;
    let Some(engine) = state.engine.clone() else {
        state.status = "Unavailable: the database engine is not ready.".into();
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.status = "Unavailable: the app is not ready.".into();
        return;
    };
    let is_pinned = state.pinned_tables.iter().any(|pin| {
        pin.profile_id == target.profile_id
            && pin.database_name == target.database
            && pin.table_name == target.table
    });
    let target = target.clone();
    std::thread::spawn(move || {
        let result = if is_pinned {
            engine
                .remove_pinned_table(
                    target.profile_id.clone(),
                    target.database.clone(),
                    target.table.clone(),
                )
                .map(|_| ())
        } else {
            engine.add_pinned_table(
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
            )
        };
        let pins = engine.pinned_tables(target.profile_id.clone(), target.database.clone());
        handle.update(move |state, _| {
            apply_pin_result(state, &target, generation, is_pinned, result, pins);
        });
    });
}

/// Applies the pin worker's outcome to the sidebar. Only the flow that still
/// owns the same context and generation may install it; stale completions are
/// dropped whole. Returns whether the result was accepted.
pub(super) fn apply_pin_result<E>(
    state: &mut State,
    target: &Target,
    generation: u64,
    was_pinned: bool,
    result: Result<(), E>,
    pins: Result<Vec<PinnedTableRecord>, E>,
) -> bool {
    if !target_current(state, target, generation) {
        return false;
    }
    match result {
        Ok(()) => {
            state.status = if was_pinned {
                "Table unpinned".into()
            } else {
                "Table pinned".into()
            };
            state.error = None;
        }
        Err(_) => {
            state.status = "Could not update pinned tables".into();
            state.error = Some("The pinned table preference could not be updated.".into());
        }
    }
    if let Ok(pins) = pins {
        let pinned_names: std::collections::HashSet<String> =
            pins.iter().map(|pin| pin.table_name.clone()).collect();
        let tables = std::mem::take(&mut state.tables);
        state.install_tables(table_sidebar_navigation::order_tables_with_pins(
            tables,
            &pinned_names,
        ));
        state.pinned_tables = pins;
    }
    true
}

fn forget_saved_filters(state: &mut State, target: Target) {
    state.table_sidebar.generation = state.table_sidebar.generation.wrapping_add(1);
    let generation = state.table_sidebar.generation;
    crate::bump_browse_preference_revision(
        state,
        (
            target.profile_id.clone(),
            target.database.clone(),
            target.table.clone(),
        ),
    );
    let Some(engine) = state.engine.clone() else {
        state.status = "Unavailable: the database engine is not ready.".into();
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.status = "Unavailable: the app is not ready.".into();
        return;
    };
    std::thread::spawn(move || {
        let existing = engine
            .read_table_browse_preference(
                target.profile_id.clone(),
                target.database.clone(),
                target.table.clone(),
            )
            .ok()
            .flatten();
        let result = engine.save_table_browse_preference(
            target.profile_id.clone(),
            target.database.clone(),
            target.table.clone(),
            cleared_filters_preference(existing.as_ref()),
        );
        handle.update(move |state, _| {
            apply_forget_result(state, &target, generation, result);
        });
    });
}

pub(super) fn apply_forget_result<E>(
    state: &mut State,
    target: &Target,
    generation: u64,
    result: Result<(), E>,
) -> bool {
    if !target_current(state, target, generation) {
        return false;
    }
    match result {
        Ok(()) => {
            state.status = "Saved filters forgotten".into();
            state.error = None;
        }
        Err(_) => {
            state.status = "Could not forget saved filters".into();
            state.error = Some("Saved filters could not be updated.".into());
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forgetting_saved_filters_keeps_the_durable_sort() {
        let sort = my_dbms_ffi::TableSortInput {
            column: "event_time".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        };
        let existing = TableBrowsePreferenceRecord {
            filters: vec![my_dbms_ffi::TableFilterInput {
                column: "id".into(),
                operator: my_dbms_ffi::TableFilterOperator::Equal,
                value: Some("4".into()),
                second_value: None,
            }],
            sort: Some(sort.clone()),
        };
        let cleared = cleared_filters_preference(Some(&existing));
        assert!(cleared.filters.is_empty());
        assert_eq!(cleared.sort, Some(sort));
        assert_eq!(
            existing.filters.len(),
            1,
            "the source preference is untouched"
        );
        assert!(cleared_filters_preference(None).sort.is_none());
    }

    fn state_for(engine: ProfileEngine) -> State {
        let mut state = State::default();
        state.profiles = vec![my_dbms_ffi::ConnectionProfileRecord {
            id: "p".into(),
            name: "P".into(),
            host: "db.example.invalid".into(),
            port: 3306,
            username: "u".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Disabled,
            default_database: None,
            folder: None,
            engine,
            d1_account_id: None,
        }];
        state.profile = Some("p".into());
        state.database = Some("db".into());
        state.table = Some("events".into());
        tabs_host::initialize(&mut state, None);
        state
    }

    #[test]
    fn query_top_100_menu_item_is_mysql_only_and_last() {
        let mysql = state_for(ProfileEngine::MySql);
        let _ = target(&mysql, "events").expect("target");
        let mysql_menu = menu();
        assert_eq!(
            mysql_menu.find(QUERY_TOP_100_ID).map(PopupItem::title),
            Some("Query Top 100 Rows")
        );
        let expected = PopupMenu::new()
            .item(PopupItem::new("copy-table-name", "Copy Table Name"))
            .item(PopupItem::new(
                "copy-create-table-sql",
                "Copy CREATE TABLE SQL",
            ))
            .item(PopupItem::new(
                "open-without-saved-filters",
                "Open without saved filters",
            ))
            .item(PopupItem::new(
                "forget-saved-filters",
                "Forget saved filters",
            ))
            .item(PopupItem::new("toggle-pin-table", "Pin/Unpin table"))
            .item(PopupItem::new(
                "toggle-table-grouping",
                "Group/Ungroup Table Names",
            ))
            .item(PopupItem::new("export-csv", "Export CSV…"))
            .item(PopupItem::new("export-json", "Export JSON…"))
            .item(PopupItem::new("export-jsonl", "Export JSON Lines…"))
            .item(PopupItem::new("export-sql", "Export SQL INSERTs…"))
            .item(PopupItem::new(VIEW_TRIGGERS_ID, VIEW_TRIGGERS_TITLE))
            .item(PopupItem::new(QUERY_TOP_100_ID, QUERY_TOP_100_TITLE));
        assert_eq!(mysql_menu, expected, "new actions are the last menu items");

        let d1 = state_for(ProfileEngine::D1);
        let _ = target(&d1, "events").expect("target");
        assert!(
            menu().find(QUERY_TOP_100_ID).is_none(),
            "MySQL-only action is absent for D1"
        );
        assert!(
            menu().find(VIEW_TRIGGERS_ID).is_none(),
            "trigger viewer is absent for D1"
        );
    }

    #[test]
    fn view_triggers_menu_action_opens_the_read_only_viewer_without_a_fetch() {
        let mut state = state_for(ProfileEngine::MySql);
        let target = target(&state, "events").expect("target");
        dispatch(
            &mut state,
            target,
            Some(VIEW_TRIGGERS_ID),
            &mut Tx::default(),
        );
        assert_eq!(state.route, Route::Overview);
        assert_eq!(
            state.overview.triggers.identity,
            Some(("p".into(), "db".into(), "events".into()))
        );
        assert!(
            state.overview.triggers.data.is_none(),
            "dispatch only requests; it never fetches on the UI thread"
        );
        // The engine is absent in this fixture, so the explicit action reports
        // an unavailable state rather than silently doing nothing.
        assert!(state.overview.triggers.unavailable);
    }

    #[test]
    fn view_triggers_dispatch_is_inert_for_d1() {
        let mut state = state_for(ProfileEngine::D1);
        let target = target(&state, "events").expect("target");
        let route = state.route;
        dispatch(
            &mut state,
            target,
            Some(VIEW_TRIGGERS_ID),
            &mut Tx::default(),
        );
        assert_eq!(state.route, route);
        assert!(state.overview.triggers.identity.is_none());
    }

    #[test]
    fn query_top_100_prefills_exact_sql_through_the_console_hook_without_a_run() {
        let mut state = state_for(ProfileEngine::MySql);
        let target = target(&state, "events").expect("target");
        dispatch(
            &mut state,
            target,
            Some(QUERY_TOP_100_ID),
            &mut Tx::default(),
        );
        assert_eq!(
            state.query_model.editor.text,
            "SELECT * FROM `db`.`events` LIMIT 100"
        );
        assert!(state.query_model.last_run_sql.is_empty());
        assert!(state.query_model.active_token.is_none());
        assert_eq!(state.query_model.result_rows, 0);
        assert!(!state.query_model.has_more);
        assert!(!state.query_model.load_more_in_flight);
        assert_eq!(
            state.query_model.message,
            "Write a query and press Command-Return"
        );
    }

    #[test]
    fn query_top_100_sql_quotes_identifiers_and_rejects_invalid_ones() {
        assert_eq!(
            top_rows_sql("my`db", "ev`ents").as_deref(),
            Some("SELECT * FROM `my``db`.`ev``ents` LIMIT 100")
        );
        assert!(top_rows_sql("", "events").is_none());
        assert!(top_rows_sql("db", "bad\0name").is_none());
        assert!(top_rows_sql("db", &"x".repeat(65)).is_none());
    }

    #[test]
    fn query_top_100_dispatch_is_inert_for_d1() {
        let mut state = state_for(ProfileEngine::D1);
        let target = target(&state, "events").expect("target");
        dispatch(
            &mut state,
            target,
            Some(QUERY_TOP_100_ID),
            &mut Tx::default(),
        );
        assert!(
            state.query_model.editor.text.is_empty(),
            "no console tab is opened for D1"
        );
    }

    #[test]
    fn grouping_toggle_is_reachable_in_the_context_menu_and_defaults_off() {
        let popup = menu();
        let item = popup.find("toggle-table-grouping").expect("menu item");
        assert_eq!(item.title(), "Group/Ungroup Table Names");

        let mut state = State::default();
        assert!(!grouping_enabled(&state));
        let target = Target {
            profile_id: "p".into(),
            database: "d".into(),
            table: "t".into(),
            tab_id: "tab".into(),
        };
        dispatch(
            &mut state,
            target.clone(),
            Some("toggle-table-grouping"),
            &mut Tx::default(),
        );
        assert!(grouping_enabled(&state));
        assert!(state.status.contains("grouped"));
        dispatch(
            &mut state,
            target,
            Some("toggle-table-grouping"),
            &mut Tx::default(),
        );
        assert!(!grouping_enabled(&state));
        assert!(state.status.contains("Flat"));
    }

    fn host_target(state: &State) -> Target {
        target(state, "events").expect("the fixture has a full destination")
    }

    fn with_clipboard(
        state: State,
        clipboard: &rune::clipboard::MemoryClipboard,
    ) -> rune::Runtime<State> {
        fn view(_: &State, _: &mut rune::Cx<State>) -> El {
            rune::el()
        }
        let mut runtime =
            rune::Runtime::new(state, view, (400.0, 300.0), rune::Env::new(true, 1.0));
        runtime.use_clipboard(clipboard);
        runtime
    }

    #[test]
    fn every_export_pick_maps_to_one_exact_format_and_unknown_picks_are_inert() {
        assert_eq!(
            export_format("export-csv"),
            Some(complete_table_export_host::Format::Csv)
        );
        assert_eq!(
            export_format("export-json"),
            Some(complete_table_export_host::Format::Json)
        );
        assert_eq!(
            export_format("export-jsonl"),
            Some(complete_table_export_host::Format::JsonLines)
        );
        assert_eq!(
            export_format("export-sql"),
            Some(complete_table_export_host::Format::Sql)
        );
        assert_eq!(export_format("copy-table-name"), None);
        assert_eq!(export_format(""), None);
    }

    #[test]
    fn copy_table_name_dispatches_the_exact_table_to_the_clipboard() {
        let clipboard = rune::clipboard::memory();
        let mut runtime = with_clipboard(state_for(ProfileEngine::MySql), &clipboard);
        let picked = host_target(&runtime.state);
        runtime.update(|state, tx| dispatch(state, picked, Some("copy-table-name"), tx));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("events")
        );
    }

    #[test]
    fn open_without_saved_filters_uses_the_current_context_and_rejects_stale_targets() {
        let mut state = state_for(ProfileEngine::MySql);
        state.tables = vec!["events".into(), "other".into()];
        state.table = Some("other".into());
        let ui_key = tabs_host::contextual_ui_key(&state, "p", "db", "events");
        state.ui_sessions.save(
            ui_key,
            browse::BrowseState {
                filters: vec![my_dbms_ffi::TableFilterInput {
                    column: "id".into(),
                    operator: my_dbms_ffi::TableFilterOperator::Equal,
                    value: Some("4".into()),
                    second_value: None,
                }],
                ..browse::BrowseState::default()
            },
        );
        let picked = host_target(&state);
        dispatch(
            &mut state,
            picked,
            Some("open-without-saved-filters"),
            &mut Tx::default(),
        );
        assert_eq!(state.table.as_deref(), Some("events"));
        assert!(
            state.sidebar_bypass_target.is_none(),
            "the one-shot bypass is consumed while choosing the table"
        );
        assert!(
            state.browse.filters.is_empty(),
            "the saved filter was bypassed"
        );

        let mut stale = state_for(ProfileEngine::MySql);
        stale.table = Some("other".into());
        let foreign = Target {
            profile_id: "foreign".into(),
            ..host_target(&stale)
        };
        dispatch(
            &mut stale,
            foreign,
            Some("open-without-saved-filters"),
            &mut Tx::default(),
        );
        assert!(stale.sidebar_bypass_target.is_none());
        assert_eq!(stale.table.as_deref(), Some("other"));
    }

    #[test]
    fn engine_backed_actions_report_unavailable_state_when_the_engine_or_handle_is_missing() {
        let mut state = state_for(ProfileEngine::MySql);
        state.engine = None;
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        let picked = host_target(&state);
        for action in [
            "copy-create-table-sql",
            "forget-saved-filters",
            "toggle-pin-table",
        ] {
            let generation = state.table_sidebar.generation;
            dispatch(&mut state, picked.clone(), Some(action), &mut Tx::default());
            assert_eq!(state.table_sidebar.generation, generation.wrapping_add(1));
            assert_eq!(
                state.status,
                "Unavailable: the database engine is not ready."
            );
        }
        let unknown_target = host_target(&state);
        dispatch(
            &mut state,
            unknown_target,
            Some("unknown-action"),
            &mut Tx::default(),
        );
        assert_eq!(
            state.status,
            "Unavailable: the database engine is not ready."
        );
    }

    #[test]
    fn create_sql_completion_copies_success_reports_failure_and_ignores_stale_generations() {
        let clipboard = rune::clipboard::memory();
        let state = state_for(ProfileEngine::MySql);
        let picked = host_target(&state);
        let generation = state.table_sidebar.generation;
        let mut runtime = with_clipboard(state, &clipboard);
        assert!(runtime.update_if(|state, tx| apply_create_sql_result(
            state,
            &picked,
            generation,
            Ok::<_, ()>("CREATE TABLE events".into()),
            tx
        )));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("CREATE TABLE events")
        );
        assert_eq!(runtime.state.status, "CREATE TABLE SQL copied");
        assert!(runtime.state.error.is_none());

        assert!(runtime.update_if(|state, tx| apply_create_sql_result(
            state,
            &picked,
            generation,
            Err::<String, _>("boom"),
            tx
        )));
        assert_eq!(runtime.state.status, "Could not copy CREATE TABLE SQL");
        assert_eq!(
            runtime.state.error.as_deref(),
            Some("The table definition could not be read. Check the connection and try again.")
        );

        let status = runtime.state.status.clone();
        assert!(!runtime.update_if(|state, tx| apply_create_sql_result(
            state,
            &picked,
            generation.wrapping_add(1),
            Ok::<_, ()>("stale".into()),
            tx
        )));
        assert_eq!(runtime.state.status, status);
    }

    #[test]
    fn forget_saved_filters_completion_handles_success_failure_and_stale_generation() {
        let mut state = state_for(ProfileEngine::MySql);
        let picked = host_target(&state);
        let generation = state.table_sidebar.generation;
        assert!(apply_forget_result(
            &mut state,
            &picked,
            generation,
            Ok::<_, ()>(())
        ));
        assert_eq!(state.status, "Saved filters forgotten");
        assert!(state.error.is_none());
        assert!(apply_forget_result(
            &mut state,
            &picked,
            generation,
            Err::<(), _>("boom")
        ));
        assert_eq!(state.status, "Could not forget saved filters");
        assert_eq!(
            state.error.as_deref(),
            Some("Saved filters could not be updated.")
        );
        let status = state.status.clone();
        assert!(!apply_forget_result(
            &mut state,
            &picked,
            generation.wrapping_add(1),
            Ok::<_, ()>(())
        ));
        assert_eq!(state.status, status);

        let mut stale = state_for(ProfileEngine::MySql);
        stale.profile = Some("other".into());
        assert!(!apply_forget_result(
            &mut stale,
            &picked,
            generation,
            Ok::<_, ()>(())
        ));
        assert!(stale.status.is_empty());
    }

    #[test]
    fn target_and_target_current_reject_absent_or_changed_context() {
        let mut empty = State::default();
        assert!(target(&empty, "events").is_none());
        empty.profile = Some("p".into());
        assert!(target(&empty, "events").is_none());
        empty.database = Some("db".into());
        assert!(target(&empty, "events").is_none());

        let state = state_for(ProfileEngine::MySql);
        let picked = host_target(&state);
        assert!(target_current(&state, &picked, 0));
        assert!(!target_current(&state, &picked, 1));
        let mut changed = state;
        changed.database = Some("other_db".into());
        assert!(!target_current(&changed, &picked, 0));
        changed.profile = Some("other".into());
        assert!(!target_current(&changed, &picked, 0));
    }

    #[test]
    fn export_picks_open_the_bounded_preflight_with_exact_selected_format() {
        for (action, expected) in [
            ("export-csv", complete_table_export_host::Format::Csv),
            ("export-json", complete_table_export_host::Format::Json),
            (
                "export-jsonl",
                complete_table_export_host::Format::JsonLines,
            ),
            ("export-sql", complete_table_export_host::Format::Sql),
        ] {
            let mut state = state_for(ProfileEngine::MySql);
            state.engine = None;
            let picked = host_target(&state);
            dispatch(&mut state, picked, Some(action), &mut Tx::default());
            assert!(state.complete_table_export_ui.open);
            assert_eq!(state.complete_table_export.format(), expected);
            assert_eq!(
                state.status,
                "Unavailable: The database engine is not ready to export. Try again."
            );
        }
    }

    fn isolated_engine() -> (
        std::path::PathBuf,
        std::sync::Arc<my_dbms_ffi::ExplorerEngine>,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "mydbms-sidebar-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("isolated engine directory");
        let engine = my_dbms_ffi::ExplorerEngine::open(
            dir.join("state.sqlite").to_string_lossy().into_owned(),
        )
        .expect("isolated engine opens");
        (dir, engine)
    }

    #[test]
    fn target_needs_a_database_and_a_mounted_tab() {
        let mut state = state_for(ProfileEngine::MySql);
        state.database = None;
        assert!(target(&state, "events").is_none());

        let mut state = state_for(ProfileEngine::MySql);
        state.tabs = None;
        assert!(target(&state, "events").is_none());
    }

    #[test]
    fn engine_backed_actions_without_a_handle_report_unavailable() {
        let (dir, engine) = isolated_engine();
        let mut state = state_for(ProfileEngine::MySql);
        state.engine = Some(engine);
        state.pinned_tables = vec![my_dbms_ffi::PinnedTableRecord {
            profile_id: "p".into(),
            database_name: "db".into(),
            table_name: "events".into(),
        }];
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        let picked = host_target(&state);
        for action in [
            "copy-create-table-sql",
            "toggle-pin-table",
            "forget-saved-filters",
        ] {
            dispatch(&mut state, picked.clone(), Some(action), &mut Tx::default());
            assert_eq!(state.status, "Unavailable: the app is not ready.");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_backed_actions_dispatch_their_workers_with_a_handle() {
        let sink = rune::App::new(rune::AppSpec::new(
            "table sidebar worker sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        let previous = ACTIVE_HANDLE.with(|handle| {
            let previous = handle.lock().unwrap().clone();
            *handle.lock().unwrap() = Some(sink.handle());
            previous
        });
        let (dir, engine) = isolated_engine();
        let mut state = state_for(ProfileEngine::MySql);
        state.engine = Some(engine);
        state.tables = vec!["events".into(), "other".into()];
        let picked = host_target(&state);
        for action in [
            "copy-create-table-sql",
            "toggle-pin-table",
            "forget-saved-filters",
        ] {
            let generation = state.table_sidebar.generation;
            dispatch(&mut state, picked.clone(), Some(action), &mut Tx::default());
            assert_eq!(state.table_sidebar.generation, generation.wrapping_add(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = previous);
        drop(sink);
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mounted_clipboard_host_frames_the_plain_tree() {
        let clipboard = rune::clipboard::memory();
        let mut runtime = with_clipboard(State::default(), &clipboard);
        runtime.frame(1.0 / 60.0);
        let _ = runtime.elements();
    }
}
