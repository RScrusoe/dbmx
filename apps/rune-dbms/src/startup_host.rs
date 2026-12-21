//! Worker-backed actions for the Swift-compatible start screen.
use crate::*;

#[derive(Clone)]
struct SavedOrigin {
    tab_id: String,
    session_id: String,
    profile: String,
    database: Option<String>,
    table: Option<String>,
    startup_generation: u64,
    action_generation: u64,
}

/// Resolve the active saved tab after the startup tab strip has mounted. All
/// connector work stays on the worker; the origin tuple prevents a late
/// completion from taking over a tab the user has since changed.
pub(super) fn restore_saved_active(state: &mut State, startup_generation: u64) {
    let Some(tab) = state.tabs.as_ref().map(|tabs| tabs.active().clone()) else {
        return;
    };
    let (Some(profile), Some(engine)) = (tab.identity.profile_id.clone(), state.engine.clone())
    else {
        return;
    };
    if !state.profiles.iter().any(|saved| saved.id == profile) {
        return;
    }
    let origin = SavedOrigin {
        tab_id: tab.id,
        session_id: tab.session_id,
        profile,
        database: tab.identity.database,
        table: tab.identity.table,
        startup_generation,
        action_generation: next_generation(&mut state.quick_connect_generation),
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    state.loading = true;
    state.status = "Restoring saved destination…".into();
    std::thread::spawn(move || {
        let result = resolve_saved_destination(engine, &origin);
        handle.update(move |state, _| complete_saved_destination(state, origin, result));
    });
}

/// Resolve catalogs for a saved tab when the user activates it after startup.
/// The current tab's cache entries are installed synchronously by tabs_host;
/// only missing/incomplete entries need worker work.
pub(super) fn restore_selected_saved_catalogs(state: &mut State) {
    let Some(tab) = state.tabs.as_ref().map(|tabs| tabs.active().clone()) else {
        return;
    };
    let (Some(profile), Some(engine)) = (tab.identity.profile_id.clone(), state.engine.clone())
    else {
        return;
    };
    if !state.profiles.iter().any(|saved| saved.id == profile)
        || selected_catalogs_are_complete(state, &tab.identity)
    {
        return;
    }
    let origin = SavedOrigin {
        tab_id: tab.id,
        session_id: tab.session_id,
        profile,
        database: tab.identity.database,
        table: tab.identity.table,
        startup_generation: state.startup_generation,
        action_generation: state.quick_connect_generation,
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    std::thread::spawn(move || {
        let result = resolve_saved_destination(engine, &origin);
        handle.update(move |state, _| {
            complete_selected_saved_catalogs(state, origin, result);
        });
    });
}

fn selected_catalogs_are_complete(state: &State, identity: &tabs::TabIdentity) -> bool {
    let Some(profile) = identity.profile_id.as_ref() else {
        return true;
    };
    let Some(databases) = state.palette_database_catalogs.get(profile) else {
        return false;
    };
    let Some(database) = identity.database.as_ref() else {
        return true;
    };
    if !databases.iter().any(|name| name == database) {
        return false;
    }
    let Some(tables) = state
        .palette_table_catalogs
        .get(&(profile.clone(), database.clone()))
    else {
        return false;
    };
    identity
        .table
        .as_ref()
        .is_none_or(|table| tables.iter().any(|name| name == table))
}

fn complete_selected_saved_catalogs(
    state: &mut State,
    origin: SavedOrigin,
    result: Result<(Vec<String>, Vec<String>), String>,
) {
    if !saved_origin_is_current(state, &origin) {
        return;
    }
    match result {
        Ok((databases, tables)) => {
            state.databases = databases.clone();
            state.install_tables(tables.clone());
            state
                .palette_database_catalogs
                .insert(origin.profile.clone(), databases);
            if let Some(database) = &origin.database {
                state
                    .palette_table_catalogs
                    .insert((origin.profile.clone(), database.clone()), tables);
            }
            if origin.table.is_none() {
                state.status = if origin.database.is_some() {
                    "Choose a table"
                } else {
                    "Choose a database"
                }
                .into();
                state.error = None;
            }
        }
        Err(message) => {
            state.status = "Saved destination unavailable".into();
            state.error = Some(message);
        }
    }
}

fn resolve_saved_destination(
    engine: Arc<ExplorerEngine>,
    origin: &SavedOrigin,
) -> Result<(Vec<String>, Vec<String>), String> {
    resolve_saved_with(
        origin.database.as_deref(),
        origin.table.as_deref(),
        || engine::database_catalog(engine.clone(), origin.profile.clone()),
        || {
            engine
                .resolve_database(
                    origin.profile.clone(),
                    origin.database.clone().unwrap_or_default(),
                )
                .map_err(|_| "The saved database could not be opened.".to_owned())
        },
        |database, refresh| {
            engine::table_catalog(
                engine.clone(),
                origin.profile.clone(),
                database.to_owned(),
                refresh,
            )
        },
    )
}

fn resolve_saved_with(
    database: Option<&str>,
    table: Option<&str>,
    databases: impl FnOnce() -> Result<Vec<String>, String>,
    resolve: impl FnOnce() -> Result<Option<String>, String>,
    mut tables: impl FnMut(&str, bool) -> Result<Vec<String>, String>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut databases = databases()?;
    let Some(database) = database else {
        return Ok((databases, Vec::new()));
    };
    if !databases.iter().any(|name| name == database) {
        let Some(exact) = resolve()? else {
            return Err("The saved database is no longer available.".into());
        };
        if exact != database {
            return Err("The saved database is no longer available.".into());
        }
        databases.push(exact);
    }
    let names = tables(database, false)?;
    let Some(table) = table else {
        return Ok((databases, names));
    };
    if names.iter().any(|name| name == table) {
        return Ok((databases, names));
    }
    let refreshed = tables(database, true)?;
    if !refreshed.iter().any(|name| name == table) {
        return Err("The saved table is no longer available. Choose another destination.".into());
    }
    Ok((databases, refreshed))
}

fn saved_origin_is_current(state: &State, origin: &SavedOrigin) -> bool {
    state.startup_generation == origin.startup_generation
        && state.quick_connect_generation == origin.action_generation
        && state.tabs.as_ref().is_some_and(|tabs| {
            let active = tabs.active();
            active.id == origin.tab_id
                && active.session_id == origin.session_id
                && active.identity.profile_id.as_deref() == Some(origin.profile.as_str())
                && active.identity.database == origin.database
                && active.identity.table == origin.table
        })
}

fn complete_saved_destination(
    state: &mut State,
    origin: SavedOrigin,
    result: Result<(Vec<String>, Vec<String>), String>,
) {
    if !saved_origin_is_current(state, &origin) {
        return;
    }
    state.loading = false;
    match result {
        Ok((databases, tables)) => {
            state.profile = Some(origin.profile.clone());
            state.database = origin.database.clone();
            state.table = origin.table.clone();
            state.databases = databases.clone();
            state.install_tables(tables.clone());
            state
                .palette_database_catalogs
                .insert(origin.profile.clone(), databases);
            if let Some(database) = &origin.database {
                state
                    .palette_table_catalogs
                    .insert((origin.profile.clone(), database.clone()), tables);
            }
            state.has_page = false;
            if let Some(table) = origin.table {
                let target = RecentQuickConnectRecord {
                    profile_id: origin.profile.clone(),
                    database_name: origin.database.unwrap_or_default(),
                    table_name: table,
                };
                complete_destination(
                    state,
                    origin.action_generation,
                    target,
                    Ok((state.databases.clone(), state.tables.clone())),
                );
            } else if origin.database.is_some() {
                state.status = "Choose a table".into();
                state.route = Route::Browse;
                state.error = None;
            } else {
                state.status = "Choose a database".into();
                state.route = Route::Browse;
                state.database_select_open = true;
                state.error = None;
            }
        }
        Err(message) => {
            state.status = "Saved destination unavailable".into();
            state.error = Some(message);
        }
    }
}

pub(super) fn request_import(s: &mut State, tx: &mut Tx) {
    if s.import_busy || s.engine.is_none() {
        return;
    }
    tx.open_file(
        FileDialogOptions { title: "Import Sequel Ace favorites".into(), ..Default::default() }
            .filter("Property list", &["plist"]),
        |s: &mut State, result, _| {
            let path = match result {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(_) => { s.import_notice = Some("Could not open the import file.".into()); return; }
            };
            let Some(engine) = s.engine.clone() else { return; };
            let mutations = s.profile_mutations.clone();
            let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else { return; };
            s.import_busy = true;
            s.import_notice = Some("Importing connections…".into());
            std::thread::spawn(move || {
                let mut saved = Vec::new();
                let result = (|| {
                    let bytes = std::fs::read(path)
                        .map_err(|_| "Could not read the import file.".to_owned())?;
                    let inputs = connection_import::parse(&bytes)
                        .map_err(|error| error.to_string())?;
                    let count = inputs.len();
                    for input in inputs {
                        let ticket = mutations.enqueue(input.id.clone());
                        let mutation_id = ticket.id();
                        let record = ticket.run_result(|| engine.save_profile(input))
                            .map_err(|_| "Import stopped before all connections were saved. Already saved connections are retained.".to_owned())?;
                        saved.push((mutation_id, record));
                    }
                    Ok::<_, String>(count)
                })();
                handle.update(move |s, _| {
                    s.import_busy = false;
                    for (mutation_id, profile) in saved {
                        profile_actions_host::upsert_imported_profile(s, mutation_id, profile);
                    }
                    s.import_notice = Some(match result {
                        Ok(count) => format!("Imported {count} connections."),
                        Err(message) => message,
                    });
                });
            });
        },
    );
}

pub(super) fn open_destination(s: &mut State, target: RecentQuickConnectRecord) {
    if s.quick_connect_pending.is_some() {
        return;
    }
    if !s.profiles.iter().any(|p| p.id == target.profile_id) {
        s.quick_connect_error = Some("That connection is no longer available.".into());
        return;
    }
    let Some(engine) = s.engine.clone() else {
        s.quick_connect_error = Some("The connection store is unavailable.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    invalidate_query_context(s);
    stash_active_browse_state(s);
    let generation = next_generation(&mut s.quick_connect_generation);
    next_generation(&mut s.database_catalog_generation);
    next_generation(&mut s.table_catalog_generation);
    next_generation(&mut s.page_generation);
    s.quick_connect_pending = Some(target.clone());
    s.quick_connect_error = None;
    s.loading = true;
    s.status = "Opening recent destination…".into();
    std::thread::spawn(move || {
        let result = resolve_destination(engine.clone(), &target);
        handle.update(move |s, _| {
            complete_destination(s, generation, target, result);
        });
    });
}

fn complete_destination(
    state: &mut State,
    generation: u64,
    target: RecentQuickConnectRecord,
    result: Result<(Vec<String>, Vec<String>), String>,
) {
    if state.quick_connect_generation != generation {
        return;
    }
    state.quick_connect_pending = None;
    state.loading = false;
    match result {
        Ok((databases, tables)) => {
            state.profile = Some(target.profile_id);
            state.database = Some(target.database_name);
            state.table = Some(target.table_name);
            state.databases = databases;
            state.install_tables(tables);
            state.browse = browse::BrowseState::default();
            state.filter_value = TextEdit::default();
            state.filter_column = None;
            state.table_search = TextEdit::default();
            state.database_search = TextEdit::default();
            state.has_page = false;
            state.route = Route::Browse;
            state.error = None;
            record_destination(state);
            request_table_page(state, false, None);
        }
        Err(message) => {
            state.quick_connect_error = Some(message);
            state.status = "Recent destination unavailable".into();
        }
    }
}

fn resolve_destination(
    engine: Arc<ExplorerEngine>,
    target: &RecentQuickConnectRecord,
) -> Result<(Vec<String>, Vec<String>), String> {
    resolve_with(
        target,
        || engine::database_catalog(engine.clone(), target.profile_id.clone()),
        || {
            engine
                .resolve_database(target.profile_id.clone(), target.database_name.clone())
                .map_err(|_| "The saved database could not be opened.".to_owned())
        },
        |refresh| {
            engine::table_catalog(
                engine.clone(),
                target.profile_id.clone(),
                target.database_name.clone(),
                refresh,
            )
        },
    )
}

fn resolve_with(
    target: &RecentQuickConnectRecord,
    databases: impl FnOnce() -> Result<Vec<String>, String>,
    resolve: impl FnOnce() -> Result<Option<String>, String>,
    mut tables: impl FnMut(bool) -> Result<Vec<String>, String>,
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut databases = databases()?;
    if !databases.contains(&target.database_name) {
        let Some(name) = resolve()? else {
            return Err(format!(
                "The database {} could not be found.",
                target.database_name
            ));
        };
        if name != target.database_name {
            return Err(format!(
                "The database {} could not be found.",
                target.database_name
            ));
        }
        databases.push(name);
    }
    let mut names = tables(false)?;
    if !names.contains(&target.table_name) {
        names = tables(true)?;
    }
    if !names.contains(&target.table_name) {
        return Err(format!(
            "The table {} could not be found in {}.",
            target.table_name, target.database_name
        ));
    }
    Ok((databases, names))
}

/// Starting a table open updates Quick Connect immediately, while the
/// success-only visited-table record waits until its page installs.
pub(super) fn record_destination(s: &mut State) {
    let (Some(engine), Some(profile), Some(database), Some(table)) = (
        s.engine.clone(),
        s.profile.clone(),
        s.database.clone(),
        s.table.clone(),
    ) else {
        return;
    };
    s.pending_recent_visit = Some((profile.clone(), database.clone(), table.clone()));
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    std::thread::spawn(move || {
        let quick_connects = engine
            .record_recent_quick_connect(profile, database, table)
            .ok()
            .and_then(|_| engine.recent_quick_connects().ok());
        if quick_connects.is_some() {
            handle.update(move |s, _| {
                if let Some(recents) = quick_connects {
                    s.quick_connects = recents;
                    s.quick_connects_loaded = true;
                }
            });
        }
    });
}

/// Records a successful browse in bounded process memory, scoped to its
/// profile/database context just like Swift's `recentTablesByContext`.
pub(super) fn record_recent_visited_table(
    s: &mut State,
    profile: &str,
    database: &str,
    table: &str,
) {
    table_sidebar_navigation::record_visit(s, profile, database, table);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_origin(state: &State) -> SavedOrigin {
        let tab = state.tabs.as_ref().unwrap().active();
        SavedOrigin {
            tab_id: tab.id.clone(),
            session_id: tab.session_id.clone(),
            profile: tab.identity.profile_id.clone().unwrap(),
            database: tab.identity.database.clone(),
            table: tab.identity.table.clone(),
            startup_generation: state.startup_generation,
            action_generation: state.quick_connect_generation,
        }
    }

    fn restored_state() -> State {
        let mut state = State {
            startup_generation: 3,
            ..State::default()
        };
        tabs_host::initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "synthetic".into(),
                        database_name: Some("tenant".into()),
                        table_name: Some("events".into()),
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "other".into(),
                        database_name: None,
                        table_name: None,
                    },
                ],
                active_tab_index: 0,
            }),
        );
        state
    }
    fn target() -> RecentQuickConnectRecord {
        RecentQuickConnectRecord {
            profile_id: "synthetic".into(),
            database_name: "tenant".into(),
            table_name: "events".into(),
        }
    }
    #[test]
    fn cached_destination_never_refreshes_catalogs() {
        let result = resolve_with(
            &target(),
            || Ok(vec!["tenant".into()]),
            || panic!("exact resolution unnecessary"),
            |refresh| {
                assert!(!refresh);
                Ok(vec!["events".into()])
            },
        );
        assert!(result.is_ok());
    }
    #[test]
    fn absent_database_uses_exact_resolution_and_absent_table_refreshes_once() {
        let mut refreshes = Vec::new();
        let result = resolve_with(
            &target(),
            || Ok(vec![]),
            || Ok(Some("tenant".into())),
            |refresh| {
                refreshes.push(refresh);
                Ok(if refresh {
                    vec!["events".into()]
                } else {
                    vec![]
                })
            },
        );
        assert!(result.is_ok());
        assert_eq!(refreshes, [false, true]);
    }
    #[test]
    fn missing_database_never_fetches_tables() {
        assert!(resolve_with(
            &target(),
            || Ok(vec![]),
            || Ok(None),
            |_| panic!("missing database")
        )
        .is_err());
    }
    #[test]
    fn missing_table_remains_an_error_after_one_refresh() {
        let mut calls = 0;
        assert!(resolve_with(
            &target(),
            || Ok(vec!["tenant".into()]),
            || panic!(),
            |_| {
                calls += 1;
                Ok(vec![])
            }
        )
        .is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn saved_restore_resolves_profile_only_and_database_only_tabs() {
        let profile_only = resolve_saved_with(
            None,
            None,
            || Ok(vec!["tenant".into()]),
            || panic!("no exact database needed"),
            |_, _| panic!("profile-only restore must not load table catalogs"),
        )
        .unwrap();
        assert_eq!(profile_only, (vec!["tenant".into()], Vec::new()));

        let database_only = resolve_saved_with(
            Some("tenant"),
            None,
            || Ok(vec!["tenant".into()]),
            || panic!("database already cataloged"),
            |database, refresh| {
                assert_eq!(database, "tenant");
                assert!(!refresh);
                Ok(vec!["events".into()])
            },
        )
        .unwrap();
        assert_eq!(
            database_only,
            (vec!["tenant".into()], vec!["events".into()])
        );
    }

    #[test]
    fn selected_saved_catalog_cache_completeness_matches_tab_depth() {
        let mut state = State::default();
        let profile_only = tabs::TabIdentity {
            profile_id: Some("p".into()),
            database: None,
            table: None,
        };
        let database_only = tabs::TabIdentity {
            profile_id: Some("p".into()),
            database: Some("d".into()),
            table: None,
        };
        let table = tabs::TabIdentity {
            profile_id: Some("p".into()),
            database: Some("d".into()),
            table: Some("t".into()),
        };
        assert!(!selected_catalogs_are_complete(&state, &profile_only));
        state
            .palette_database_catalogs
            .insert("p".into(), vec!["d".into()]);
        assert!(selected_catalogs_are_complete(&state, &profile_only));
        assert!(!selected_catalogs_are_complete(&state, &database_only));
        state
            .palette_table_catalogs
            .insert(("p".into(), "d".into()), vec!["t".into()]);
        assert!(selected_catalogs_are_complete(&state, &database_only));
        assert!(selected_catalogs_are_complete(&state, &table));
        assert!(!selected_catalogs_are_complete(
            &state,
            &tabs::TabIdentity {
                table: Some("missing".into()),
                ..table
            }
        ));
    }

    #[test]
    fn selected_saved_catalog_completion_updates_only_the_current_context() {
        let mut state = State {
            startup_generation: 3,
            ..State::default()
        };
        tabs_host::initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "synthetic".into(),
                        database_name: None,
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "other-profile".into(),
                        database_name: Some("other-db".into()),
                        table_name: Some("other-table".into()),
                    },
                ],
                active_tab_index: 1,
            }),
        );
        state.profile = Some("other-profile".into());
        state.database = Some("other-db".into());
        state.table = Some("other-table".into());
        let origin = saved_origin(&state);
        complete_selected_saved_catalogs(
            &mut state,
            origin,
            Ok((vec!["other-db".into()], vec!["other-table".into()])),
        );
        assert_eq!(state.databases, ["other-db"]);
        assert_eq!(state.tables, ["other-table"]);
        assert_eq!(
            state
                .palette_table_catalogs
                .get(&("other-profile".into(), "other-db".into())),
            Some(&vec!["other-table".into()])
        );
    }

    #[test]
    fn late_selected_catalog_completion_after_switch_cannot_replace_active_catalogs() {
        let mut state = restored_state();
        let origin = saved_origin(&state);
        state.databases = vec!["second-context".into()];
        state.tables = vec!["second-context-table".into()];
        state.tabs.as_mut().unwrap().select(1).unwrap();
        complete_selected_saved_catalogs(
            &mut state,
            origin,
            Ok((vec!["late-db".into()], vec!["late-table".into()])),
        );
        assert_eq!(state.databases, ["second-context"]);
        assert_eq!(state.tables, ["second-context-table"]);
        assert!(!state.palette_database_catalogs.contains_key("synthetic"));
    }

    #[test]
    fn restore_saved_active_without_handle_leaves_loading_false() {
        let mut state = restored_state();
        state.profiles = vec![my_dbms_ffi::ConnectionProfileRecord {
            id: "synthetic".into(),
            name: "Synthetic".into(),
            host: "db.invalid".into(),
            port: 3306,
            username: "test".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: my_dbms_ffi::ProfileEngine::MySql,
            d1_account_id: None,
        }];
        let path = std::env::temp_dir().join(format!(
            "mydbms-startup-no-handle-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        state.engine = Some(
            ExplorerEngine::open(path.to_string_lossy().into_owned()).expect("test engine opens"),
        );
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = None);

        let generation = state.startup_generation;
        assert!(!state.loading);
        restore_saved_active(&mut state, generation);
        assert!(!state.loading);
    }

    #[test]
    fn saved_restore_catalog_failure_is_reported_without_installing_destination() {
        let mut state = restored_state();
        let origin = saved_origin(&state);
        complete_saved_destination(
            &mut state,
            origin,
            Err("database catalog unavailable".into()),
        );
        assert!(!state.loading);
        assert_eq!(state.error.as_deref(), Some("database catalog unavailable"));
        assert_eq!(state.table.as_deref(), None);
    }

    #[test]
    fn late_saved_restore_after_tab_switch_is_ignored() {
        let mut state = restored_state();
        state.loading = true;
        let origin = saved_origin(&state);
        state.tabs.as_mut().unwrap().select(1).unwrap();
        complete_saved_destination(
            &mut state,
            origin,
            Ok((vec!["tenant".into()], vec!["events".into()])),
        );
        assert!(state.databases.is_empty());
        assert!(state.loading);
    }

    #[test]
    fn late_saved_restore_after_startup_retry_is_ignored() {
        let mut state = restored_state();
        let origin = saved_origin(&state);
        next_generation(&mut state.startup_generation);
        complete_saved_destination(
            &mut state,
            origin,
            Ok((vec!["tenant".into()], vec!["events".into()])),
        );
        assert!(state.databases.is_empty());
    }

    #[test]
    fn stale_resolution_completion_cannot_replace_newer_startup_or_navigation_state() {
        let mut state = State::default();
        state.quick_connect_generation = 8;
        state.quick_connect_pending = Some(target());
        state.profile = Some("newer-profile".into());
        state.database = Some("newer-db".into());
        state.table = Some("newer-table".into());
        state.loading = true;
        complete_destination(
            &mut state,
            7,
            target(),
            Err("stale error must not surface".into()),
        );
        assert_eq!(state.profile.as_deref(), Some("newer-profile"));
        assert_eq!(state.database.as_deref(), Some("newer-db"));
        assert_eq!(state.table.as_deref(), Some("newer-table"));
        assert_eq!(state.quick_connect_pending, Some(target()));
        assert!(state.loading);
        assert!(state.quick_connect_error.is_none());
    }

    #[test]
    fn current_resolution_failure_completes_the_pending_host_action() {
        let mut state = State::default();
        state.quick_connect_generation = 8;
        state.quick_connect_pending = Some(target());
        state.loading = true;
        complete_destination(
            &mut state,
            8,
            target(),
            Err("The table events could not be found in tenant.".into()),
        );
        assert!(state.quick_connect_pending.is_none());
        assert!(!state.loading);
        assert_eq!(
            state.quick_connect_error.as_deref(),
            Some("The table events could not be found in tenant.")
        );
        assert_eq!(state.status, "Recent destination unavailable");
    }

    fn profile_record(id: &str) -> my_dbms_ffi::ConnectionProfileRecord {
        my_dbms_ffi::ConnectionProfileRecord {
            id: id.into(),
            name: "Synthetic".into(),
            host: "db.invalid".into(),
            port: 3306,
            username: "test".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: my_dbms_ffi::ProfileEngine::MySql,
            d1_account_id: None,
        }
    }

    fn tabs_state(profile: &str, database: Option<&str>, table: Option<&str>) -> State {
        let mut state = State {
            startup_generation: 3,
            ..State::default()
        };
        tabs_host::initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![startup_session::SavedSessionTab {
                    profile_id: profile.into(),
                    database_name: database.map(str::to_owned),
                    table_name: table.map(str::to_owned),
                }],
                active_tab_index: 0,
            }),
        );
        state
    }

    fn test_engine(suffix: &str) -> Arc<ExplorerEngine> {
        let path = std::env::temp_dir().join(format!(
            "mydbms-startup-{suffix}-{:?}.sqlite",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        ExplorerEngine::open(path.to_string_lossy().into_owned()).expect("engine opens")
    }

    #[test]
    fn completed_saved_destination_installs_an_exact_table_destination() {
        let mut state = restored_state();
        state.loading = true;
        state.databases = vec!["stale".into()];
        let origin = saved_origin(&state);
        complete_saved_destination(
            &mut state,
            origin,
            Ok((vec!["tenant".into()], vec!["events".into()])),
        );
        assert!(!state.loading);
        assert_eq!(state.profile.as_deref(), Some("synthetic"));
        assert_eq!(state.database.as_deref(), Some("tenant"));
        assert_eq!(state.table.as_deref(), Some("events"));
        assert_eq!(state.databases, ["tenant"]);
        assert_eq!(state.tables, ["events"]);
        assert_eq!(
            state.palette_database_catalogs.get("synthetic"),
            Some(&vec!["tenant".to_owned()])
        );
        assert_eq!(
            state
                .palette_table_catalogs
                .get(&("synthetic".into(), "tenant".into())),
            Some(&vec!["events".to_owned()])
        );
        assert!(!state.has_page);
        assert_eq!(state.route, Route::Browse);
        assert!(state.error.is_none());
    }

    #[test]
    fn completed_saved_destination_stops_at_database_or_profile_depth() {
        let mut database_only = tabs_state("synthetic", Some("tenant"), None);
        database_only.loading = true;
        let origin = saved_origin(&database_only);
        complete_saved_destination(
            &mut database_only,
            origin,
            Ok((vec!["tenant".into()], vec!["events".into()])),
        );
        assert_eq!(database_only.status, "Choose a table");
        assert_eq!(database_only.table, None);
        assert_eq!(database_only.route, Route::Browse);
        assert!(!database_only.database_select_open);
        assert_eq!(
            database_only
                .palette_table_catalogs
                .get(&("synthetic".into(), "tenant".into())),
            Some(&vec!["events".to_owned()])
        );

        let mut profile_only = tabs_state("synthetic", None, None);
        profile_only.loading = true;
        let origin = saved_origin(&profile_only);
        complete_saved_destination(
            &mut profile_only,
            origin,
            Ok((vec!["tenant".into()], Vec::new())),
        );
        assert_eq!(profile_only.status, "Choose a database");
        assert_eq!(profile_only.database, None);
        assert!(profile_only.database_select_open);
        assert!(!profile_only
            .palette_table_catalogs
            .contains_key(&("synthetic".into(), String::new())));
    }

    #[test]
    fn selected_catalog_completion_reports_depth_and_failure() {
        let mut database_only = tabs_state("synthetic", Some("tenant"), None);
        let origin = saved_origin(&database_only);
        complete_selected_saved_catalogs(
            &mut database_only,
            origin,
            Ok((vec!["tenant".into()], vec!["events".into()])),
        );
        assert_eq!(database_only.status, "Choose a table");
        assert!(database_only.error.is_none());

        let mut profile_only = tabs_state("synthetic", None, None);
        let origin = saved_origin(&profile_only);
        complete_selected_saved_catalogs(
            &mut profile_only,
            origin,
            Ok((vec!["tenant".into()], Vec::new())),
        );
        assert_eq!(profile_only.status, "Choose a database");

        let mut failed = restored_state();
        let origin = saved_origin(&failed);
        complete_selected_saved_catalogs(
            &mut failed,
            origin,
            Err("table catalog unavailable".into()),
        );
        assert_eq!(failed.status, "Saved destination unavailable");
        assert_eq!(failed.error.as_deref(), Some("table catalog unavailable"));
        assert!(failed.databases.is_empty());
    }

    #[test]
    fn restore_entry_points_stop_before_worker_dispatch_without_context() {
        let mut empty = State::default();
        restore_saved_active(&mut empty, 1);
        restore_selected_saved_catalogs(&mut empty);
        assert!(!empty.loading);

        let mut without_profile_record = restored_state();
        restore_saved_active(&mut without_profile_record, 3);
        restore_selected_saved_catalogs(&mut without_profile_record);
        assert!(!without_profile_record.loading);

        let mut without_engine = restored_state();
        without_engine.profiles = vec![profile_record("synthetic")];
        restore_saved_active(&mut without_engine, 3);
        restore_selected_saved_catalogs(&mut without_engine);
        assert!(!without_engine.loading);

        let mut unknown_profile = restored_state();
        unknown_profile.profiles = vec![profile_record("different")];
        unknown_profile.engine = Some(test_engine("unknown-profile"));
        restore_saved_active(&mut unknown_profile, 3);
        restore_selected_saved_catalogs(&mut unknown_profile);
        assert!(!unknown_profile.loading);

        let mut without_tab_identity = restored_state();
        without_tab_identity.profiles = vec![profile_record("synthetic")];
        without_tab_identity.engine = Some(test_engine("no-identity"));
        without_tab_identity
            .tabs
            .as_mut()
            .unwrap()
            .active_mut()
            .identity
            .profile_id = None;
        restore_saved_active(&mut without_tab_identity, 3);
        restore_selected_saved_catalogs(&mut without_tab_identity);
        assert!(!without_tab_identity.loading);
    }

    #[test]
    fn restore_with_no_active_handle_leaves_state_untouched() {
        let mut state = restored_state();
        state.profiles = vec![profile_record("synthetic")];
        state.engine = Some(test_engine("no-handle"));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        restore_saved_active(&mut state, 3);
        restore_selected_saved_catalogs(&mut state);
        assert!(!state.loading);
        assert!(state.databases.is_empty());
    }

    #[test]
    fn opening_a_recent_destination_reports_missing_context_and_no_handle() {
        let mut state = State::default();
        open_destination(&mut state, target());
        assert_eq!(
            state.quick_connect_error.as_deref(),
            Some("That connection is no longer available.")
        );

        state.quick_connect_error = None;
        state.profiles = vec![profile_record("synthetic")];
        open_destination(&mut state, target());
        assert_eq!(
            state.quick_connect_error.as_deref(),
            Some("The connection store is unavailable.")
        );

        state.quick_connect_error = None;
        state.quick_connect_pending = Some(target());
        let generation = state.quick_connect_generation;
        open_destination(&mut state, target());
        assert_eq!(state.quick_connect_generation, generation);
        assert!(state.quick_connect_error.is_none());

        state.quick_connect_pending = None;
        state.engine = Some(test_engine("no-handle-open"));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        open_destination(&mut state, target());
        assert!(state.quick_connect_pending.is_none());
        assert!(!state.loading);
    }

    #[test]
    fn resolving_missing_profiles_reports_an_error_without_tables() {
        let engine = test_engine("missing-profile");
        let target = target();
        let err = resolve_destination(engine.clone(), &target).unwrap_err();
        assert!(!err.is_empty());
        assert!(!err.contains("SELECT"));
        let origin = SavedOrigin {
            tab_id: "tab".into(),
            session_id: "session".into(),
            profile: "synthetic".into(),
            database: Some("tenant".into()),
            table: Some("events".into()),
            startup_generation: 3,
            action_generation: 1,
        };
        assert!(resolve_saved_destination(engine, &origin).is_err());
    }

    #[test]
    fn recording_requires_a_full_destination_context_and_import_guards_idle_state() {
        let mut state = State::default();
        record_destination(&mut state);
        assert!(state.pending_recent_visit.is_none());
        state.engine = Some(test_engine("record"));
        record_destination(&mut state);
        assert!(state.pending_recent_visit.is_none());
        state.profile = Some("synthetic".into());
        state.database = Some("tenant".into());
        state.table = Some("events".into());
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        record_destination(&mut state);
        assert_eq!(
            state.pending_recent_visit,
            Some(("synthetic".into(), "tenant".into(), "events".into()))
        );

        request_import(&mut state, &mut Tx::default());
        assert!(!state.import_busy);
        state.import_busy = true;
        request_import(&mut state, &mut Tx::default());
        assert!(state.import_busy);
        assert!(state.import_notice.is_none());
    }

    fn install_test_handle() -> (App<State>, Option<rune::AppHandle<State>>) {
        let sink = App::new(AppSpec::new(
            "startup host worker sink",
            (100.0, 100.0),
            State::default,
            crate::view,
        ));
        let previous = ACTIVE_HANDLE.with(|handle| {
            let previous = handle.lock().expect("handle lock").clone();
            *handle.lock().expect("handle lock") = Some(sink.handle());
            previous
        });
        (sink, previous)
    }

    fn restore_test_handle(previous: Option<rune::AppHandle<State>>, sink: App<State>) {
        ACTIVE_HANDLE.with(|handle| *handle.lock().expect("handle lock") = previous);
        drop(sink);
    }

    #[test]
    fn saved_resolution_accepts_an_exact_database_match_and_one_table_refresh() {
        let result = resolve_saved_with(
            Some("tenant"),
            Some("events"),
            || Ok(vec![]),
            || Ok(Some("tenant".into())),
            |database, refresh| {
                assert_eq!(database, "tenant");
                Ok(if refresh {
                    vec!["events".into()]
                } else {
                    vec![]
                })
            },
        )
        .unwrap();
        assert_eq!(result, (vec!["tenant".into()], vec!["events".into()]));
    }

    #[test]
    fn saved_resolution_rejects_a_renamed_or_missing_database() {
        let renamed = resolve_saved_with(
            Some("tenant"),
            Some("events"),
            || Ok(vec![]),
            || Ok(Some("renamed".into())),
            |_, _| panic!("a renamed database has no table catalog"),
        )
        .unwrap_err();
        let missing = resolve_saved_with(
            Some("tenant"),
            Some("events"),
            || Ok(vec![]),
            || Ok(None),
            |_, _| panic!("a missing database has no table catalog"),
        )
        .unwrap_err();
        assert_eq!(renamed, "The saved database is no longer available.");
        assert_eq!(missing, "The saved database is no longer available.");
    }

    #[test]
    fn saved_resolution_reports_a_table_missing_after_refresh() {
        let error = resolve_saved_with(
            Some("tenant"),
            Some("events"),
            || Ok(vec!["tenant".into()]),
            || panic!("already cataloged"),
            |_, _| Ok(vec![]),
        )
        .unwrap_err();
        assert_eq!(
            error,
            "The saved table is no longer available. Choose another destination."
        );
    }

    #[test]
    fn resolution_rejects_a_renamed_or_missing_database_exactly() {
        let renamed = resolve_with(
            &target(),
            || Ok(vec![]),
            || Ok(Some("renamed".into())),
            |_| panic!("renamed database has no table catalog"),
        )
        .unwrap_err();
        assert_eq!(renamed, "The database tenant could not be found.");

        let result = resolve_with(
            &target(),
            || Ok(vec![]),
            || Ok(Some("tenant".into())),
            |refresh| Ok(if refresh { vec![] } else { vec![] }),
        )
        .unwrap_err();
        assert_eq!(result, "The table events could not be found in tenant.");
    }

    #[test]
    fn catalog_completeness_handles_profile_only_and_unlisted_database() {
        let state = State::default();
        let identity = tabs::TabIdentity {
            profile_id: None,
            database: Some("tenant".into()),
            table: Some("events".into()),
        };
        assert!(selected_catalogs_are_complete(&state, &identity));

        let identity = tabs::TabIdentity {
            profile_id: Some("synthetic".into()),
            database: Some("tenant".into()),
            table: None,
        };
        assert!(!selected_catalogs_are_complete(&state, &identity));
    }

    #[test]
    fn restore_entry_points_dispatch_workers_when_a_handle_is_available() {
        let (sink, previous) = install_test_handle();
        let mut state = restored_state();
        state.profiles = vec![profile_record("synthetic")];
        state.engine = Some(test_engine("restore-worker"));
        state.palette_database_catalogs.entries.clear();
        let startup_generation = state.startup_generation;
        restore_saved_active(&mut state, startup_generation);
        assert!(state.loading);
        assert_eq!(state.status, "Restoring saved destination…");

        let mut other = restored_state();
        other.profiles = vec![profile_record("synthetic")];
        other.engine = Some(test_engine("restore-catalogs-worker"));
        other.palette_database_catalogs.entries.clear();
        restore_selected_saved_catalogs(&mut other);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn opening_a_recent_destination_dispatches_a_worker_and_bumps_context_generations() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        state.profiles = vec![profile_record("synthetic")];
        state.engine = Some(test_engine("open-worker"));
        let generation = state.quick_connect_generation;
        let page_generation = state.page_generation;
        open_destination(&mut state, target());
        assert!(state.quick_connect_generation > generation);
        assert!(state.page_generation > page_generation);
        assert_eq!(state.quick_connect_pending, Some(target()));
        assert!(state.loading);
        assert_eq!(state.status, "Opening recent destination…");
        restore_test_handle(previous, sink);
    }

    #[test]
    fn recording_a_destination_dispatches_a_worker_with_a_handle() {
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        state.engine = Some(test_engine("record-worker"));
        state.profile = Some("synthetic".into());
        state.database = Some("tenant".into());
        state.table = Some("events".into());
        record_destination(&mut state);
        assert_eq!(
            state.pending_recent_visit,
            Some(("synthetic".into(), "tenant".into(), "events".into()))
        );
        restore_test_handle(previous, sink);
    }

    fn import_plist_bytes() -> Vec<u8> {
        let value = plist::Value::Dictionary(
            [(
                "hostname".to_owned(),
                plist::Value::String("db.example.invalid".to_owned()),
            )]
            .into_iter()
            .collect(),
        );
        let mut bytes = Vec::new();
        value.to_writer_xml(&mut bytes).expect("plist writes");
        bytes
    }

    fn import_runtime() -> (
        rune::Runtime<State>,
        App<State>,
        Option<rune::AppHandle<State>>,
    ) {
        fn view(_: &State, _: &mut rune::Cx<State>) -> El {
            rune::el()
        }
        let (sink, previous) = install_test_handle();
        let mut state = State::default();
        state.engine = Some(test_engine("import-worker"));
        let runtime = rune::Runtime::new(state, view, (400.0, 300.0), rune::Env::new(true, 1.0));
        (runtime, sink, previous)
    }

    #[test]
    fn file_import_dispatches_cancelled_unreadable_and_valid_worker_paths() {
        let (mut cancelled, sink, previous) = import_runtime();
        cancelled.update(|state, tx| request_import(state, tx));
        cancelled.frame(1.0 / 60.0);
        assert!(cancelled.file_dialog().is_some());
        cancelled.resolve_file_dialog(None).unwrap();
        assert!(cancelled.state.import_notice.is_none());
        restore_test_handle(previous, sink);

        let (mut unreadable, sink, previous) = import_runtime();
        unreadable.update(|state, tx| request_import(state, tx));
        unreadable.frame(1.0 / 60.0);
        let missing = std::env::temp_dir().join(format!(
            "mydbms-startup-missing-{}.plist",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        unreadable.resolve_file_dialog(Some(missing)).unwrap();
        unreadable.frame(1.0 / 60.0);
        assert!(unreadable.state.import_busy);
        assert_eq!(
            unreadable.state.import_notice.as_deref(),
            Some("Importing connections…")
        );
        std::thread::sleep(std::time::Duration::from_millis(80));
        restore_test_handle(previous, sink);

        let path = std::env::temp_dir().join(format!(
            "mydbms-startup-import-{}.plist",
            std::process::id()
        ));
        std::fs::write(&path, import_plist_bytes()).unwrap();
        let (mut valid, sink, previous) = import_runtime();
        valid.update(|state, tx| request_import(state, tx));
        valid.frame(1.0 / 60.0);
        valid.resolve_file_dialog(Some(path.clone())).unwrap();
        valid.frame(1.0 / 60.0);
        assert!(valid.state.import_busy);
        std::thread::sleep(std::time::Duration::from_millis(400));
        let _ = std::fs::remove_file(&path);
        restore_test_handle(previous, sink);
    }

    #[test]
    fn already_catalogued_table_returns_without_a_refresh() {
        let result = resolve_with(
            &target(),
            || Ok(vec!["tenant".into()]),
            || panic!("the database is already catalogued"),
            |refresh| {
                assert!(!refresh);
                Ok(vec!["events".into()])
            },
        )
        .unwrap();
        assert_eq!(result, (vec!["tenant".into()], vec!["events".into()]));
    }
}
