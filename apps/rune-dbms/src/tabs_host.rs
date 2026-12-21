//! Mounted context-tab host: the pure workspace owns identities and limits;
//! this module connects its effects to Rune state and the retained engine.
use super::*;
use crate::query::query_view::QueryConsoleModel;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tabs::{BrowseRequest, Effect, TabIdentity, TabWorkspace};
use tabs_view::{TabPresentation, TabsViewAccent, TabsViewHost, TabsViewState};

static SESSION_SAVE_GENERATION: AtomicU64 = AtomicU64::new(0);
type SaveJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct SaveState {
    pending: Option<SaveJob>,
    running: bool,
}

#[derive(Default)]
struct SessionWriter {
    state: Mutex<SaveState>,
    idle: Condvar,
}

impl SessionWriter {
    fn schedule(self: &Arc<Self>, job: SaveJob) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending = Some(job);
        if !state.running {
            state.running = true;
            let writer = Arc::clone(self);
            std::thread::spawn(move || writer.run());
        }
    }

    fn run(&self) {
        loop {
            let job = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.pending.take() {
                    Some(job) => job,
                    None => {
                        state.running = false;
                        self.idle.notify_all();
                        return;
                    }
                }
            };
            // A failed write or callback must not strand shutdown or later saves.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    }

    fn flush(&self) {
        // Shutdown can spare only ~2s for a save before terminating (see Swift's
        // applicationShouldTerminate), so stop waiting instead of hanging forever.
        const DEADLINE: Duration = Duration::from_secs(2);
        let deadline = Instant::now() + DEADLINE;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.running {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _timed_out) = self
                .idle
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    }
}

fn session_writer() -> &'static Arc<SessionWriter> {
    static WRITER: OnceLock<Arc<SessionWriter>> = OnceLock::new();
    WRITER.get_or_init(|| Arc::new(SessionWriter::default()))
}

pub(super) fn flush_session_save() {
    session_writer().flush();
}

fn allocate(state: &mut State) -> (String, String) {
    state.tab_sequence = state.tab_sequence.wrapping_add(1);
    let serial = state.tab_sequence;
    (
        format!("rune-tab-{serial}"),
        format!("rune-tab-session-{serial}"),
    )
}

pub(super) fn initialize(state: &mut State, saved: Option<startup_session::SavedSession>) {
    let mut workspace = TabWorkspace::new(|| ("rune-tab-1".into(), "rune-tab-session-1".into()));
    state.tab_sequence = 1;
    if let Some(saved) = saved {
        for (index, saved_tab) in saved.tabs.iter().enumerate() {
            let tab = if index == 0 {
                workspace.active_mut()
            } else {
                let _ = workspace.add_blank(|| allocate(state));
                workspace.active_mut()
            };
            tab.identity = tabs::saved_identity(
                &saved_tab.profile_id,
                saved_tab.database_name.clone(),
                saved_tab.table_name.clone(),
            );
        }
        let _ = workspace.select(saved.active_tab_index);
    }
    state.tabs = Some(workspace);
    refresh_presentations(state);
}

pub(super) fn refresh_presentations(state: &mut State) {
    let Some(workspace) = state.tabs.as_ref() else {
        return;
    };
    let mut table_counts: HashMap<&str, usize> = HashMap::new();
    for tab in workspace.tabs() {
        if let Some(table) = tab.identity.table.as_deref() {
            *table_counts.entry(table).or_default() += 1;
        }
    }
    state.tab_items = workspace
        .tabs()
        .iter()
        .map(|tab| {
            let profile = tab
                .identity
                .profile_id
                .as_deref()
                .and_then(|id| state.profiles.iter().find(|p| p.id == id));
            // Mirrors ExplorerViewModel.title(profiles:) exactly: database +
            // profile (+ optional table), then database alone, profile alone,
            // then the blank tab.
            let title = match (&tab.identity.database, profile) {
                (Some(database), Some(profile)) => match &tab.identity.table {
                    Some(table) => format!("{} · {database} › {table}", profile.name),
                    None => format!("{} · {database}", profile.name),
                },
                (Some(database), None) => database.clone(),
                (None, Some(profile)) => format!("{} · Choose database", profile.name),
                (None, None) => "New Tab".to_owned(),
            };
            let color_token = tab
                .identity
                .profile_id
                .as_deref()
                .and_then(|id| state.profiles.iter().find(|profile| profile.id == id))
                .and_then(|profile| {
                    connections::connection_display_color(
                        profile,
                        &state.color_tags,
                        &state.folder_colors,
                    )
                })
                .filter(|token| crate::profile_editor::color_tag(token).is_some())
                .map(str::to_owned);
            TabPresentation::new(
                tab.id.clone(),
                title,
                tab.identity.profile_id.is_some() && tab.identity.database.is_some(),
            )
            .with_color_token(color_token)
            .with_database_label(
                table_counts
                    .get(tab.identity.table.as_deref().unwrap_or(""))
                    .is_some_and(|count| *count > 1)
                    .then(|| tab.identity.database.clone())
                    .flatten(),
            )
        })
        .collect();
}

pub(super) fn active_tab_id(state: &State) -> String {
    state
        .tabs
        .as_ref()
        .map(|tabs| tabs.active().id.clone())
        .unwrap_or_default()
}

pub(super) fn active_session_id(state: &State) -> String {
    state
        .tabs
        .as_ref()
        .map(|tabs| tabs.active().session_id.clone())
        .unwrap_or_else(|| "rune-main".into())
}

fn ui_key_for_tab(tab_id: &str, identity: &TabIdentity) -> Option<String> {
    let (Some(profile), Some(database), Some(table)) = (
        identity.profile_id.as_deref(),
        identity.database.as_deref(),
        identity.table.as_deref(),
    ) else {
        return None;
    };
    Some(format!(
        "{}:{}",
        tab_id,
        super::grid_table_key(profile, database, table)
    ))
}

pub(super) fn contextual_ui_key(
    state: &State,
    profile: &str,
    database: &str,
    table: &str,
) -> String {
    format!(
        "{}:{}",
        active_tab_id(state),
        super::grid_table_key(profile, database, table)
    )
}

pub(super) fn navigation_changed(state: &mut State) {
    state.pending_scratchpad_return = None;
    super::next_generation(&mut state.quick_connect_generation);
    state.quick_connect_pending = None;
    navigation_host::cancel_pending_history(state, true);
    sync_active_identity(state);
    persist_navigation(state);
}

/// Reconciles the active tab's identity with the navigation context that owns
/// the visible page. Navigation entries which set the context directly (saved
/// destination restore, recent-destination open) do not go through
/// `navigation_changed`, so the identity would otherwise stay stale for the
/// lifetime of the page and invalidate every cell action on it.
pub(super) fn sync_active_identity(state: &mut State) {
    if let Some(tabs) = state.tabs.as_mut() {
        tabs.active_mut().identity = TabIdentity {
            profile_id: state.profile.clone(),
            database: state.database.clone(),
            table: state.table.clone(),
        };
    }
    refresh_presentations(state);
}

pub(super) fn persist_navigation(state: &State) {
    let (Some(engine), Some(tabs), Some(handle)) = (
        state.engine.clone(),
        state.tabs.as_ref(),
        super::ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())),
    ) else {
        return;
    };
    let saved = tabs::SavedSession::new(
        tabs.tabs()
            .iter()
            .map(|tab| tabs::SavedTab {
                profile_id: tab.identity.profile_id.clone().unwrap_or_default(),
                database_name: tab.identity.database.clone(),
                table_name: tab.identity.table.clone(),
            })
            .collect(),
        tabs.active_index(),
    );
    let Some(json) = saved.encode() else { return };
    let generation = SESSION_SAVE_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    session_writer().schedule(Box::new(move || {
        let result = engine.write_app_setting(settings::keys::SAVED_SESSION.into(), json);
        handle.update(move |state, _| {
            if generation == SESSION_SAVE_GENERATION.load(Ordering::SeqCst) {
                if result.is_err() {
                    state.status = "Tab session could not be saved".into();
                    state.error = Some("The saved tab list could not be updated.".into());
                }
            }
        });
    }));
}

pub(super) fn snapshot_active(state: &mut State) {
    let active_id = state.tabs.as_ref().map(|tabs| tabs.active().id.clone());
    if let Some(tab) = state.tabs.as_mut().map(|tabs| tabs.active_mut()) {
        tab.route = match state.route {
            Route::Sql => "sql",
            _ => "browse",
        }
        .to_owned();
        tab.sql = state.query_model.editor.text.clone();
        tab.grid_find_text = state.grid_find_text.text.clone();
    }
    if let Some(active_id) = active_id {
        let grid = std::mem::take(&mut state.query_grid);
        let mut runtime = tabs_runtime::QueryTabRuntime::take(grid, &mut state.query_model);
        runtime.capture_query_context(state);
        state.query_tab_runtime.insert(active_id, runtime);
    }
}

/// Reconciles the process-global connection badge when the active tab changes.
/// The badge describes a single connection, so switching tabs can otherwise
/// leave it reporting the tab we just left. Reset only where the outcome is
/// known: a blank tab has no connection, while a different profile with a
/// fresh page request is about to fetch one whose completion settles
/// Connected/Failed. A no-load restore must not claim Connecting because no
/// completion will follow to resolve it.
fn reconcile_connection_status_on_switch(
    state: &mut State,
    previous_profile: Option<&String>,
    tab: &TabIdentity,
    request_page: bool,
) {
    if tab.profile_id.is_none() {
        state.set_connection_status(ConnectionStatus::Disconnected);
    } else if request_page
        && tab.database.is_some()
        && tab.table.is_some()
        && previous_profile != tab.profile_id.as_ref()
    {
        state.set_connection_status(ConnectionStatus::Connecting);
    }
}

/// Retains the live browse grid for the outgoing tab. Call right after
/// `stash_active_browse_state` on every tab switch: the decoded page then
/// survives the switch and can be reinstalled without an FFI transfer.
pub(super) fn retain_active_browse_grid(state: &mut State) {
    if !state.has_page || state.browse.filter_loading {
        return;
    }
    let (Some(profile), Some(database), Some(table)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        return;
    };
    let table_key = super::grid_table_key(&profile, &database, &table);
    if state.grid_key.as_deref() != Some(table_key.as_str()) {
        return;
    }
    let ui_key = contextual_ui_key(state, &profile, &database, &table);
    // Identity comes from the request that produced the installed page, never
    // from the current browse controls: a filter draft or page-size change
    // edited since the page arrived must not make the old page look current.
    let Some(input) = state
        .displayed_browse_request
        .as_ref()
        .map(|displayed| displayed.input.clone())
    else {
        return;
    };
    state.browse_retained.insert(
        ui_key,
        browse_retained::RetainedBrowsePage {
            grid: std::mem::take(&mut state.grid),
            table_key,
            input,
            secondary_sorts: state.browse.secondary_sorts.clone(),
            keyset_cursor: state.browse.keyset_cursor.clone(),
            has_more: state.grid_has_more,
            status: state.status.clone(),
            retained_data_error: state.retained_data_error.clone(),
            page_loaded_at: state.page_loaded_at,
            data_revision: state.installed_page_revision,
        },
    );
    state.has_page = false;
}

/// Reinstalls the retained page for the current tab+table when it still
/// describes the request this tab would make. Returns whether it did, in which
/// case the caller must not dispatch a page request.
fn try_restore_retained_browse(state: &mut State) -> bool {
    let (Some(profile), Some(database), Some(table)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        return false;
    };
    let table_key = super::grid_table_key(&profile, &database, &table);
    let ui_key = contextual_ui_key(state, &profile, &database, &table);
    let input = TableBrowseInput {
        offset: state.browse.offset,
        page_size: state.browse.page_size,
        sort: state.browse.sort.clone(),
        filters: state.browse.filters.clone(),
        default_sort: None,
    };
    let revision = state.browse_retained.revision(&table_key);
    let Some(page) = state.browse_retained.take_if_matches(
        &ui_key,
        &table_key,
        &input,
        &state.browse.secondary_sorts,
        state.browse.keyset_cursor.as_deref(),
        revision,
    ) else {
        return false;
    };
    state.grid = page.grid;
    state.grid_key = Some(table_key.clone());
    state.has_page = true;
    state.grid_has_more = page.has_more;
    state.installed_page_revision = page.data_revision;
    state.status = page.status;
    state.retained_data_error = page.retained_data_error;
    state.page_loaded_at = page.page_loaded_at;
    state.page_freshness_label = page
        .page_loaded_at
        .map(|loaded| {
            freshness_label_for(browse_refresh_host::monotonic_now().saturating_sub(loaded))
        })
        .unwrap_or_default();
    state.displayed_browse_request = Some(DisplayedBrowseRequest {
        context: SelectedExportContext::capture(state),
        input: page.input,
    });
    state.loading = false;
    state.error = None;
    state.browse.filter_loading = false;
    if state.filter_editor_key.as_deref() != Some(table_key.as_str()) {
        let columns = state.grid.column_metadata();
        state
            .filter_editor
            .restore(&columns, &state.browse.filters, &state.browse.filter_draft);
        state.filter_editor_key = Some(table_key);
    }
    if let Some(inspected) = state.browse.inspected_row.clone() {
        if let Some(index) = (0..state.grid.row_count())
            .find(|index| state.grid.row_identity_at(*index) == Some(inspected.as_str()))
        {
            state.inspector = grid::inspector::inspect_row(&state.grid, index);
        }
    }
    state.grid.set_find_query(state.grid_find_text.text.clone());
    // The retained page proves this context connected successfully; no page
    // completion will follow to settle a Connecting state.
    state.set_connection_status(ConnectionStatus::Connected);
    true
}

/// The surface a route's user starts from: the browse grid or catalog search,
/// the SQL editor, Overview's refresh control or Settings' first control.
/// Diagnostics and the connections landing own no single surface.
fn surface_key(state: &State) -> Option<&'static str> {
    match state.route {
        Route::Browse if state.table.is_some() => Some("browse-grid"),
        // Without a table the catalog search is the surface; without a
        // database the connection list in the sidebar is.
        Route::Browse if state.database.is_some() => Some("table-search"),
        Route::Browse => Some("connection-profile-list"),
        Route::Sql => Some("sql-editor"),
        Route::Overview => Some("refresh-table-overview"),
        Route::Settings => Some("theme-mode-segmented"),
        _ => None,
    }
}

/// Whether `key` names an element of the route's own surface. Focus on any of
/// them survives a switch, so it must not be taken away; focus left on the
/// departing tab's surface does not.
fn focus_is_inside(route: Route, key: Option<&str>) -> bool {
    let Some(key) = key else {
        return false;
    };
    match route {
        Route::Browse => {
            key == "browse-grid"
                || key == "database-select-trigger"
                || key.starts_with("browse-")
                || key.starts_with("filter-")
                || key == "filter-value"
                || key.starts_with("connection-")
                || key == "table-search"
        }
        Route::Sql => key == "sql-editor" || key.starts_with("query-"),
        Route::Overview => key == "refresh-table-overview",
        Route::Settings => key == "theme-mode-segmented",
        _ => true,
    }
}

/// Put focus on the destination's natural surface after a tab switch, close or
/// route change. The departing tab's focused element unmounts with it, so
/// without this focus stays unset until the user clicks or tabs from the start.
/// `focus_when_shown` waits for the surface to mount in this same commit.
pub(super) fn focus_surface(state: &State, tx: &mut Tx) {
    let Some(surface) = surface_key(state) else {
        return;
    };
    if focus_is_inside(state.route, tx.focused()) {
        return;
    }
    tx.focus_when_shown(surface, false);
}

/// Focus the destination surface even when the departing tab had focus on the
/// same route: a newly added or duplicated tab mounts a fresh surface.
pub(super) fn focus_new_surface(state: &State, tx: &mut Tx) {
    if let Some(surface) = surface_key(state) {
        tx.focus_when_shown(surface, false);
    }
}

pub(super) fn restore_active(state: &mut State, request_page: bool) {
    let Some(tab) = state.tabs.as_ref().map(|tabs| tabs.active().clone()) else {
        return;
    };
    let previous_profile = state.profile.clone();
    let previous_context = (state.profile.clone(), state.database.clone());
    let previous_overview_identity = super::overview::overview_identity(state);
    super::invalidate_query_context(state);
    if let Some(runtime) = state.query_tab_runtime.remove(&tab.id) {
        runtime.apply_query_context(state);
        state.query_grid = runtime.restore(&mut state.query_model);
    } else {
        state.query_grid = grid::GridState::default();
        state.query_model.editor = rune::TextEdit::new(tab.sql.clone());
        state.query_model.note_editor_changed();
        state.query_model.row_limit = QueryConsoleModel::default().row_limit;
        state.query_model.message = "Write a query and press Command-Return".into();
        state.query_model.error = None;
        state.query_model.result_rows = 0;
        state.query_model.has_more = false;
    }
    state.profile = tab.identity.profile_id.clone();
    reconcile_connection_status_on_switch(
        state,
        previous_profile.as_ref(),
        &tab.identity,
        request_page,
    );
    state.database = tab.identity.database.clone();
    state.table = tab.identity.table.clone();
    // Compare and data-quality overlays are mounted globally, so a result
    // already displayed under the previous tab would otherwise survive the
    // switch. Clear only these overlays; the main overview stays untouched.
    if super::overview::overview_identity(state) != previous_overview_identity {
        super::overview::cross_tenant_compare::close(state);
        super::overview::cross_tenant_compare::invalidate(state);
        super::overview::data_quality::invalidate(state);
    }
    // Catalog arrays are presentation state shared by the current context.
    // Swap them from the matching process caches (or clear them) immediately
    // so a cross-profile tab never briefly displays the previous tab's names.
    // Returning to a tab of the same profile/database reuses the live array:
    // re-cloning thousands of names on every table switch is pure waste.
    if state.profile != previous_context.0 {
        state.databases = state
            .profile
            .as_ref()
            .and_then(|profile| state.palette_database_catalogs.get(profile))
            .cloned()
            .unwrap_or_default();
    }
    if (state.profile.clone(), state.database.clone()) != previous_context {
        state.install_tables(match (&state.profile, &state.database) {
            (Some(profile), Some(database)) => state
                .palette_table_catalogs
                .get(&(profile.clone(), database.clone()))
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        });
    }
    state.recent_databases.clear();
    state.database_search.replace_text("");
    state.table_search.replace_text("");
    state.route = if tab.route == "sql" {
        Route::Sql
    } else {
        Route::Browse
    };
    state.grid_find_text.replace_text(tab.grid_find_text);
    state.filter_editor_key = None;
    state.filter_editor = filter_editor::FilterEditorModel::default();
    state.has_page = false;
    state.grid_has_more = false;
    state.grid_key = None;
    state.grid = grid::GridState::default();
    reset_row_detail_state(state);
    state.loading = false;
    state.error = None;
    if let (Some(profile), Some(database), Some(table)) =
        (&state.profile, &state.database, &state.table)
    {
        let key = contextual_ui_key(state, profile, database, table);
        state.browse = state.ui_sessions.get(&key);
        if let Some(initial) = state
            .tabs
            .as_mut()
            .and_then(TabWorkspace::take_active_initial_request)
        {
            state.browse.offset = initial.offset;
            state.browse.page_size = initial.page_size;
            state.browse.filters = initial.filters;
            state.browse.sort = initial.sort;
        }
        state.filter_value.replace_text(
            state
                .browse
                .filters
                .first()
                .and_then(|f| f.value.clone())
                .unwrap_or_default(),
        );
        state.filter_column = state.browse.filters.first().map(|f| f.column.clone());
        state.filter_editor_key = None;
        if request_page {
            state.browse.fetch_mode = super::keyset_fetch_mode(state, false);
            if !try_restore_retained_browse(state) {
                super::request_table_page(state, false, None);
            }
        }
    } else {
        state.browse = browse::BrowseState::default();
        state.table_search.replace_text("");
    }
    refresh_presentations(state);
    if request_page {
        super::startup_host::restore_selected_saved_catalogs(state);
    }
}

pub(super) fn select(state: &mut State, id: &str, tx: &mut Tx) {
    select_impl(state, id, Some(tx));
}

/// Select a tab where no `Tx` is in reach (a worker page completion): the
/// switch still restores the tab, but focus waits for the next user input.
pub(super) fn select_without_focus(state: &mut State, id: &str) {
    select_impl(state, id, None);
}

fn select_impl(state: &mut State, id: &str, mut tx: Option<&mut Tx>) {
    if active_tab_id(state) == id {
        return;
    }
    state.pending_scratchpad_return = None;
    super::next_generation(&mut state.quick_connect_generation);
    state.quick_connect_pending = None;
    let cancelled_history = navigation_host::cancel_pending_history(state, false);
    if !cancelled_history {
        super::stash_active_browse_state(state);
        snapshot_active(state);
        retain_active_browse_grid(state);
    }
    let _ = state
        .tabs
        .as_mut()
        .and_then(|tabs| tabs.select_id(id).ok().flatten());
    restore_active(state, true);
    if let Some(tx) = tx.as_deref_mut() {
        focus_surface(state, tx);
    }
    persist_navigation(state);
}

pub(super) fn add(state: &mut State) {
    state.pending_scratchpad_return = None;
    super::next_generation(&mut state.quick_connect_generation);
    state.quick_connect_pending = None;
    let cancelled_history = navigation_host::cancel_pending_history(state, false);
    if !cancelled_history {
        super::stash_active_browse_state(state);
        snapshot_active(state);
        retain_active_browse_grid(state);
    }
    let pair = allocate(state);
    if let Some(tabs) = state.tabs.as_mut() {
        let _ = tabs.add_blank(|| pair.clone());
    }
    restore_active(state, false);
    persist_navigation(state);
}

/// Opens the clicked table in one new tab. `add` snapshots the active tab's
/// browse and query state before switching the workspace to the new tab.
pub(super) fn open_table_in_new_tab(state: &mut State, table: String) {
    add(state);
    super::choose_table(state, table, false);
}

/// Open a new SQL console tab carrying only the exact SQL bytes. `add` snapshots
/// the active tab, so generation/result isolation is unchanged; nothing here
/// dispatches a run or pins the previous tab's result to the new tab.
pub(super) fn open_sql_console_with_sql(state: &mut State, sql: String) {
    if !state.tabs.as_ref().is_some_and(TabWorkspace::can_add) {
        return;
    }
    add(state);
    if let Some(tabs) = state.tabs.as_mut() {
        let tab = tabs.active_mut();
        tab.route = "sql".to_owned();
        tab.sql = sql.clone();
    }
    state.route = Route::Sql;
    refresh_presentations(state);
    state.query_model.editor = rune::TextEdit::new(sql);
    state.query_model.note_editor_changed();
    state.query_model.last_run_sql.clear();
    state.query_model.last_run_source.clear();
    state.query_model.result_rows = 0;
    state.query_model.has_more = false;
    state.query_model.load_more_in_flight = false;
    state.query_model.error = None;
    state.query_model.message = "Write a query and press Command-Return".into();
    state.query_grid = grid::GridState::default();
    persist_navigation(state);
}

pub(super) fn duplicate(state: &mut State) {
    // A no-op (blank tab or tab cap) must not snapshot the active tab:
    // snapshot_active takes the query grid and clears the SQL editor, and the
    // early return would leave that state unrestored.
    if !state.tabs.as_ref().is_some_and(TabWorkspace::can_duplicate) {
        return;
    }
    if navigation_host::cancel_pending_history(state, false) {
        restore_active(state, false);
    }
    super::stash_active_browse_state(state);
    snapshot_active(state);
    retain_active_browse_grid(state);
    let request = BrowseRequest {
        offset: 0,
        page_size: state.browse.page_size,
        filters: state.browse.filters.clone(),
        sort: state.browse.sort.clone(),
    };
    let pair = allocate(state);
    let result = state
        .tabs
        .as_mut()
        .map(|tabs| tabs.duplicate(request, || pair.clone()));
    if matches!(result, Some(Ok(_))) {
        super::next_generation(&mut state.quick_connect_generation);
        state.quick_connect_pending = None;
        restore_active(state, true);
        persist_navigation(state);
    }
}

/// Context-menu "Duplicate Tab" must clone the right-clicked tab, not whichever
/// tab was active. Guard on the target first so a no-op never changes context,
/// then select it so the shared duplicate path snapshots and clones its state.
fn duplicate_target(state: &mut State, id: &str, tx: &mut Tx) {
    let target_duplicable = state.tabs.as_ref().is_some_and(|tabs| {
        tabs.can_add()
            && tabs
                .tabs()
                .iter()
                .find(|tab| tab.id == id)
                .is_some_and(|tab| {
                    tab.identity.profile_id.is_some() && tab.identity.database.is_some()
                })
    });
    if !target_duplicable {
        return;
    }
    if active_tab_id(state) != id {
        select(state, id, tx);
    }
    duplicate(state);
}

/// A tab close waiting for the user to confirm discarding an unrun draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingTabClose {
    pub tab_id: String,
    pub title: String,
    pub dont_ask_again: bool,
}

/// Whether closing `id` would discard SQL or filter text the user has not run.
pub(super) fn tab_has_unsaved_draft(state: &State, id: &str) -> bool {
    let Some(tab) = state
        .tabs
        .as_ref()
        .and_then(|tabs| tabs.tabs().iter().find(|tab| tab.id == id))
    else {
        return false;
    };
    if active_tab_id(state) == id {
        return active_draft_dirty(state);
    }
    let sql_dirty = !tab.sql.trim().is_empty()
        && state
            .query_tab_runtime
            .get(&tab.id)
            .is_none_or(|runtime| runtime.last_run_source != tab.sql);
    let filter_dirty = ui_key_for_tab(&tab.id, &tab.identity)
        .and_then(|key| state.ui_sessions.peek(&key))
        .is_some_and(|browse| browse.draft_dirty);
    sql_dirty || filter_dirty
}

fn active_draft_dirty(state: &State) -> bool {
    let editor = &state.query_model.editor;
    let sql_dirty =
        !editor.text.trim().is_empty() && editor.text != state.query_model.last_run_source;
    sql_dirty || filter_draft_dirty(state)
}

/// Whether the filter editor holds rows that would apply differently from the
/// installed filters. Nothing is dirty while no table's editor is installed.
pub(super) fn filter_draft_dirty(state: &State) -> bool {
    if state.filter_editor_key.is_none() {
        return false;
    }
    let columns = state.grid.column_metadata();
    !state.filter_editor.draft_matches_applied(
        &columns,
        <State as filter_editor_view::FilterEditorHost>::filter_conversion_revision(state),
        |column, value| {
            <State as filter_editor_view::FilterEditorHost>::convert_filter_value(
                state, column, value,
            )
        },
    )
}

pub(super) fn close(state: &mut State, id: &str, tx: &mut Tx) {
    if state.pending_tab_close.is_some() {
        return;
    }
    if !state.skip_tab_close_confirmation && tab_has_unsaved_draft(state, id) {
        let title = state
            .tab_items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.label().0.to_owned())
            .unwrap_or_else(|| "This tab".to_owned());
        state.pending_tab_close = Some(PendingTabClose {
            tab_id: id.to_owned(),
            title,
            dont_ask_again: false,
        });
        return;
    }
    close_now(state, id, tx);
}

pub(super) fn confirm_close(state: &mut State, tx: &mut Tx) {
    let Some(pending) = state.pending_tab_close.take() else {
        return;
    };
    if pending.dont_ask_again {
        state.skip_tab_close_confirmation = true;
    }
    close_now(state, &pending.tab_id, tx);
}

pub(super) fn cancel_close(state: &mut State) {
    state.pending_tab_close = None;
}

fn close_now(state: &mut State, id: &str, tx: &mut Tx) {
    let Some(index) = state
        .tabs
        .as_ref()
        .and_then(|tabs| tabs.tabs().iter().position(|tab| tab.id == id))
    else {
        return;
    };
    let cancelled_history = navigation_host::cancel_pending_history(state, false);
    let was_active = state
        .tabs
        .as_ref()
        .is_some_and(|tabs| tabs.active_index() == index);
    let closed_tab_id = state
        .tabs
        .as_ref()
        .and_then(|tabs| tabs.tabs().get(index))
        .map(|tab| tab.id.clone());
    let closed_ui_key = state
        .tabs
        .as_ref()
        .and_then(|tabs| tabs.tabs().get(index))
        .and_then(|tab| ui_key_for_tab(&tab.id, &tab.identity));
    if was_active && !cancelled_history {
        super::stash_active_browse_state(state);
        snapshot_active(state);
    }
    if was_active {
        super::next_generation(&mut state.quick_connect_generation);
        state.quick_connect_pending = None;
    }
    let pair = allocate(state);
    let effect = state
        .tabs
        .as_mut()
        .and_then(|tabs| tabs.close(id, || pair.clone()).ok());
    if let Some(Effect::ClearSession { session_id }) = effect {
        clear_session(state, session_id);
    }
    if let Some(closed_tab_id) = closed_tab_id {
        state.query_tab_runtime.remove(&closed_tab_id);
        state.browse_presentation.reset_tab(&closed_tab_id);
        state.browse_refresh.dispose_tab(&closed_tab_id);
    }
    if let Some(closed_ui_key) = closed_ui_key {
        state.ui_sessions.remove(&closed_ui_key);
        state.browse_retained.remove(&closed_ui_key);
    }
    if was_active {
        restore_active(state, true);
        focus_surface(state, tx);
    } else {
        refresh_presentations(state);
    }
    persist_navigation(state);
}

/// The confirm-on-close sheet's body. The caller wraps it in the modal layer.
pub(super) fn close_confirmation_view(state: &State, kit: &Kit) -> El {
    let pending = state
        .pending_tab_close
        .as_ref()
        .expect("close confirmation is mounted only while a close is pending");
    col()
        .key("tab-close-content")
        .w_full()
        .gap(12.0)
        .child(
            text("Close tab and discard changes?")
                .font(rune::TextStyle::new(16.0, 600.0))
                .color(kit.c.text_base)
                .key("tab-close-title"),
        )
        .child(
            text(format!(
                "{} has SQL or filter text that has not run. Closing it discards that draft.",
                pending.title
            ))
            .font(kit.ty.body)
            .color(kit.c.text_muted)
            .wrap()
            .key("tab-close-detail"),
        )
        .child(
            Checkbox::new(pending.dont_ask_again)
                .label("Don't ask again")
                .on_toggle(|state: &mut State| {
                    if let Some(pending) = state.pending_tab_close.as_mut() {
                        pending.dont_ask_again = !pending.dont_ask_again;
                    }
                })
                .build(kit)
                .key("tab-close-dont-ask"),
        )
        .child(
            row()
                .key("tab-close-actions")
                .w_full()
                .gap(8.0)
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Neutral)
                        .on_press(cancel_close)
                        .build(kit)
                        .key("tab-close-cancel")
                        // Destructive sheet: Return keeps the tab.
                        .default_button(),
                )
                .child(
                    Button::new("Close Tab")
                        .variant(ButtonVariant::Danger)
                        .on_press_tx(confirm_close)
                        .build(kit)
                        .key("tab-close-confirm"),
                ),
        )
}

fn clear_session(state: &State, session_id: String) {
    let (Some(engine), Some(handle)) = (
        state.engine.clone(),
        super::ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())),
    ) else {
        return;
    };
    std::thread::spawn(move || {
        let result =
            engine::clear_table_session_with(&engine::FfiBrowsePageApi::new(engine), session_id);
        if let Err(error) = result {
            handle.update(move |state, _| {
                state.status = "Tab session cleanup failed".into();
                state.error = Some(error);
            });
        }
    });
}

pub(super) fn reorder(state: &mut State, id: &str, destination: usize) {
    // Reordering never switches tabs, so keep the active tab: restoring the
    // pre-jump workspace here would yank the user to the history source tab.
    navigation_host::cancel_pending_history(state, true);
    if let Some(workspace) = state.tabs.as_mut() {
        let _ = workspace.move_to(id, destination);
    }
    refresh_presentations(state);
    persist_navigation(state);
}

pub(super) fn switch_by_cycle(state: &mut State, forward: bool, tx: &mut Tx) {
    if !state.tabs.as_ref().is_some_and(TabWorkspace::can_cycle) {
        return;
    }
    super::next_generation(&mut state.quick_connect_generation);
    state.quick_connect_pending = None;
    let cancelled_history = navigation_host::cancel_pending_history(state, false);
    if !cancelled_history {
        super::stash_active_browse_state(state);
        snapshot_active(state);
        retain_active_browse_grid(state);
    }
    if state
        .tabs
        .as_mut()
        .and_then(|tabs| tabs.cycle(forward))
        .is_some()
    {
        restore_active(state, true);
        focus_surface(state, tx);
    }
}

impl TabsViewHost for State {
    fn tabs_view_items(&self) -> &[TabPresentation] {
        &self.tab_items
    }
    fn tabs_view_active_id(&self) -> &str {
        self.tabs
            .as_ref()
            .map(|t| t.active().id.as_str())
            .unwrap_or("")
    }
    fn tabs_view_can_add(&self) -> bool {
        self.tabs.as_ref().is_some_and(TabWorkspace::can_add)
    }
    fn tabs_view_accent(&self, kit: &rune_kit::Kit) -> TabsViewAccent {
        TabsViewAccent {
            color: kit.c.text_accent,
            wash: kit.alpha(kit.c.text_accent, 0.15),
        }
    }
    fn tabs_view_state(&self) -> &TabsViewState {
        &self.tabs_view
    }
    fn tabs_view_state_mut(&mut self) -> &mut TabsViewState {
        &mut self.tabs_view
    }
    fn tabs_view_select(&mut self, id: &str, tx: &mut Tx) {
        select(self, id, tx);
    }
    fn tabs_view_add(&mut self) {
        add(self);
    }
    fn tabs_view_close(&mut self, id: &str, tx: &mut Tx) {
        close(self, id, tx);
    }
    fn tabs_view_duplicate(&mut self, id: &str, tx: &mut Tx) {
        duplicate_target(self, id, tx);
    }
    fn tabs_view_reorder(&mut self, id: &str, destination_index: usize) {
        reorder(self, id, destination_index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(second: startup_session::SavedSessionTab) -> State {
        let mut state = State::default();
        initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "first-profile".into(),
                        database_name: Some("first-db".into()),
                        table_name: Some("first-table".into()),
                    },
                    second,
                ],
                active_tab_index: 0,
            }),
        );
        state.profile = Some("first-profile".into());
        state.database = Some("first-db".into());
        state.table = Some("first-table".into());
        state.databases = vec!["first-db".into()];
        state.tables = vec!["first-table".into()];
        state
    }

    fn profile(id: &str, name: &str) -> my_dbms_ffi::ConnectionProfileRecord {
        my_dbms_ffi::ConnectionProfileRecord {
            id: id.into(),
            name: name.into(),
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

    #[test]
    fn sync_active_identity_reconciles_only_the_active_tab() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second".into(),
            database_name: Some("other-db".into()),
            table_name: Some("other-table".into()),
        });
        let inactive_before = state.tabs.as_ref().unwrap().tabs()[0].identity.clone();
        state.tabs.as_mut().unwrap().select(1).unwrap();
        state.profile = Some("first-profile".into());
        state.database = Some("reconciled-db".into());
        state.table = Some("reconciled-table".into());

        sync_active_identity(&mut state);

        let tabs = state.tabs.as_ref().unwrap();
        assert_eq!(
            tabs.active().identity,
            TabIdentity {
                profile_id: Some("first-profile".into()),
                database: Some("reconciled-db".into()),
                table: Some("reconciled-table".into()),
            }
        );
        assert_eq!(tabs.tabs()[0].identity, inactive_before);
    }

    #[test]
    fn tab_titles_follow_explorer_view_model_five_branches() {
        let mut state = State::default();
        state.profiles = vec![profile("p1", "Local")];
        initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("d".into()),
                        table_name: Some("t".into()),
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("d".into()),
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: String::new(),
                        database_name: Some("d".into()),
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: None,
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: String::new(),
                        database_name: None,
                        table_name: None,
                    },
                ],
                active_tab_index: 0,
            }),
        );
        let titles = state
            .tab_items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            titles,
            [
                "Local · d › t",
                "Local · d",
                "d",
                "Local · Choose database",
                "New Tab"
            ]
        );
    }

    #[test]
    fn clashing_tab_titles_get_database_suffix() {
        let clash = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("first-table".into()),
        });
        assert_eq!(
            clash
                .tab_items
                .iter()
                .map(|item| item.database_label.as_deref())
                .collect::<Vec<_>>(),
            [Some("first-db"), Some("second-db")]
        );

        let unique = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        assert!(
            unique
                .tab_items
                .iter()
                .all(|item| item.database_label.is_none()),
            "distinct table names must not append a database"
        );
    }

    #[test]
    fn duplicate_at_tab_cap_is_a_no_op_and_keeps_sql_console() {
        let mut state = State::default();
        initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: (1..=8)
                    .map(|index| startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some(format!("db{index}")),
                        table_name: None,
                    })
                    .collect(),
                active_tab_index: 0,
            }),
        );
        state.query_model.editor = rune::TextEdit::new("select cap".to_owned());
        let active = active_tab_id(&state);
        let generation = state.quick_connect_generation;

        duplicate(&mut state);

        assert_eq!(active_tab_id(&state), active);
        assert_eq!(state.query_model.editor.text, "select cap");
        assert!(state.query_tab_runtime.is_empty());
        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), 8);
        assert_eq!(state.quick_connect_generation, generation);
    }

    #[test]
    fn duplicate_on_blank_tab_is_a_no_op_and_keeps_sql_console() {
        let mut state = State::default();
        initialize(&mut state, None);
        state.query_model.editor = rune::TextEdit::new("select blank".to_owned());
        let active = active_tab_id(&state);
        let generation = state.quick_connect_generation;

        duplicate(&mut state);

        assert_eq!(active_tab_id(&state), active);
        assert_eq!(state.query_model.editor.text, "select blank");
        assert!(state.query_tab_runtime.is_empty());
        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), 1);
        assert_eq!(state.quick_connect_generation, generation);
    }

    #[test]
    fn cycle_with_one_tab_is_a_no_op_and_keeps_sql_console() {
        let mut state = State::default();
        initialize(&mut state, None);
        state.query_model.editor = rune::TextEdit::new("select one".to_owned());
        let active = active_tab_id(&state);
        let generation = state.quick_connect_generation;

        switch_by_cycle(&mut state, true, &mut Tx::default());
        switch_by_cycle(&mut state, false, &mut Tx::default());

        assert_eq!(active_tab_id(&state), active);
        assert_eq!(state.query_model.editor.text, "select one");
        assert!(state.query_tab_runtime.is_empty());
        assert_eq!(state.quick_connect_generation, generation);
    }

    #[test]
    fn context_menu_duplicate_copies_the_clicked_tab() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        select(&mut state, "rune-tab-2", &mut Tx::default());
        state.query_model.editor = rune::TextEdit::new("select from second".to_owned());
        if let Some(tab) = state.tabs.as_mut().map(|tabs| tabs.active_mut()) {
            tab.route = "sql".to_owned();
        }
        state.route = super::super::Route::Sql;
        select(&mut state, "rune-tab-1", &mut Tx::default());
        assert_eq!(active_tab_id(&state), "rune-tab-1");

        state.tabs_view_duplicate("rune-tab-2", &mut Tx::default());

        assert_eq!(active_tab_id(&state), "rune-tab-3");
        assert_eq!(state.profile.as_deref(), Some("second-profile"));
        assert_eq!(state.database.as_deref(), Some("second-db"));
        assert_eq!(state.table.as_deref(), Some("second-table"));
        {
            let tabs = state.tabs.as_ref().unwrap().tabs();
            assert_eq!(tabs.len(), 3);
            assert!(tabs.iter().any(|tab| tab.id == "rune-tab-1"
                && tab.identity.profile_id.as_deref() == Some("first-profile")));
        }
        // ⌘D deep-copies the tab: the new console keeps the source draft and route.
        assert_eq!(state.query_model.editor.text, "select from second");
        assert_eq!(
            state.route,
            super::super::Route::Sql,
            "the duplicate opens in the same route as its source"
        );
        // The copy is independent: editing one tab cannot change the other.
        state
            .query_model
            .editor
            .replace_text("edited in duplicate".to_owned());
        select(&mut state, "rune-tab-2", &mut Tx::default());
        assert_eq!(state.query_model.editor.text, "select from second");
    }

    #[test]
    fn active_tabs_follow_applied_accent_in_both_appearances() {
        let mut state = State::default();
        state.settings.initialize_accent(Some("#9255D9"));
        for dark in [false, true] {
            let kit = app_kit(&state, dark);
            let accent = state.tabs_view_accent(&kit);
            assert_eq!(accent.color, kit.c.text_accent);
            assert_eq!(accent.wash, kit.alpha(kit.c.text_accent, 0.15));
            assert_eq!(accent.color, crate::theme::color("#9255d9"));
        }
        state.settings.reset_accent();
        let kit = app_kit(&state, true);
        assert_eq!(state.tabs_view_accent(&kit).color, kit.c.text_accent);
    }

    #[test]
    fn tab_presentations_carry_the_connection_color_with_folder_inheritance() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state.profiles = vec![
            profile("first-profile", "First"),
            profile("second-profile", "Second"),
        ];
        state.profiles[1].folder = Some("Staging".into());
        state
            .color_tags
            .insert("first-profile".into(), "red".into());
        state
            .folder_colors
            .insert("Staging".into(), "purple".into());
        refresh_presentations(&mut state);
        assert_eq!(state.tab_items[0].color_token.as_deref(), Some("red"));
        assert_eq!(
            state.tab_items[1].color_token.as_deref(),
            Some("purple"),
            "a tab without its own tag inherits its folder color"
        );

        state
            .color_tags
            .insert("second-profile".into(), "not-a-color".into());
        refresh_presentations(&mut state);
        assert!(
            state.tab_items[1].color_token.is_none(),
            "unknown tokens must not decorate a tab"
        );
    }

    #[test]
    fn reorder_keeps_active_session_and_cached_browse_state() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        let key = contextual_ui_key(&state, "first-profile", "first-db", "first-table");
        state.ui_sessions.save(
            key.clone(),
            browse::BrowseState {
                offset: 75,
                selected_row: Some("row-1".into()),
                ..Default::default()
            },
        );
        let session = active_session_id(&state);
        reorder(&mut state, "rune-tab-1", 1);
        assert_eq!(
            state
                .tab_items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["rune-tab-2", "rune-tab-1"]
        );
        assert_eq!(active_tab_id(&state), "rune-tab-1");
        assert_eq!(active_session_id(&state), session);
        assert_eq!(state.ui_sessions.get(&key).offset, 75);
        assert_eq!(
            state.ui_sessions.get(&key).selected_row.as_deref(),
            Some("row-1")
        );
    }

    #[test]
    fn closing_a_tab_drops_its_ui_session_without_touching_live_tabs() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        let closed_key = contextual_ui_key(&state, "first-profile", "first-db", "first-table");
        state.ui_sessions.save(
            closed_key.clone(),
            browse::BrowseState {
                offset: 42,
                ..Default::default()
            },
        );
        let live_key = contextual_ui_key(&state, "second-profile", "second-db", "second-table");
        state.ui_sessions.save(
            live_key.clone(),
            browse::BrowseState {
                offset: 9,
                ..Default::default()
            },
        );
        assert_eq!(state.ui_sessions.len(), 2);

        select(&mut state, "rune-tab-2", &mut Tx::default());
        close(&mut state, "rune-tab-1", &mut Tx::default());

        assert_eq!(
            state.ui_sessions.len(),
            1,
            "the closed tab must not keep a bounded-cache slot"
        );
        assert_eq!(state.ui_sessions.get(&live_key).offset, 9);
    }

    #[test]
    fn selecting_saved_profile_only_tab_installs_its_database_catalog() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: None,
            table_name: None,
        });
        state
            .palette_database_catalogs
            .insert("second-profile".into(), vec!["second-db".into()]);
        select(&mut state, "rune-tab-2", &mut Tx::default());
        assert_eq!(state.profile.as_deref(), Some("second-profile"));
        assert_eq!(state.databases, ["second-db"]);
        assert!(state.tables.is_empty());
    }

    #[test]
    fn switching_to_a_tab_in_the_same_database_reuses_the_live_catalogs() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "first-profile".into(),
            database_name: Some("first-db".into()),
            table_name: Some("second-table".into()),
        });
        state.install_tables(vec!["live-only".into()]);
        let revision = state.tables_revision;

        select(&mut state, "rune-tab-2", &mut Tx::default());

        assert_eq!(state.profile.as_deref(), Some("first-profile"));
        assert_eq!(state.databases, ["first-db"]);
        assert_eq!(
            state.tables,
            ["live-only"],
            "the shared catalog must not be rebuilt from the cache"
        );
        assert_eq!(state.tables_revision, revision);
    }

    #[test]
    fn selecting_saved_database_only_tab_installs_matching_table_catalog() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: None,
        });
        state
            .palette_database_catalogs
            .insert("second-profile".into(), vec!["second-db".into()]);
        state.palette_table_catalogs.insert(
            ("second-profile".into(), "second-db".into()),
            vec!["second-table".into()],
        );
        select(&mut state, "rune-tab-2", &mut Tx::default());
        assert_eq!(state.database.as_deref(), Some("second-db"));
        assert_eq!(state.databases, ["second-db"]);
        assert_eq!(state.tables, ["second-table"]);
    }

    #[test]
    fn selecting_saved_table_tab_never_exposes_previous_profile_catalogs() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state
            .palette_database_catalogs
            .insert("second-profile".into(), vec!["second-db".into()]);
        state.palette_table_catalogs.insert(
            ("second-profile".into(), "second-db".into()),
            vec!["second-table".into()],
        );
        select(&mut state, "rune-tab-2", &mut Tx::default());
        assert_eq!(state.profile.as_deref(), Some("second-profile"));
        assert_eq!(state.database.as_deref(), Some("second-db"));
        assert_eq!(state.table.as_deref(), Some("second-table"));
        assert_eq!(state.databases, ["second-db"]);
        assert_eq!(state.tables, ["second-table"]);
    }

    #[test]
    fn initialize_blanks_saved_table_without_database_and_keeps_it_with_one() {
        let mut state = State::default();
        initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: None,
                        table_name: Some("orphan".into()),
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("d".into()),
                        table_name: Some("orders".into()),
                    },
                ],
                active_tab_index: 0,
            }),
        );
        let tabs = state.tabs.as_ref().unwrap().tabs();
        assert_eq!(tabs[0].identity.profile_id.as_deref(), Some("p1"));
        assert_eq!(tabs[0].identity.database, None);
        assert_eq!(tabs[0].identity.table, None);
        assert_eq!(tabs[1].identity.profile_id.as_deref(), Some("p1"));
        assert_eq!(tabs[1].identity.database.as_deref(), Some("d"));
        assert_eq!(tabs[1].identity.table.as_deref(), Some("orders"));
    }

    #[test]
    fn restoring_tab_without_saved_runtime_uses_default_row_limit() {
        let mut state = State::default();
        initialize(&mut state, None);
        state.query_model.row_limit = 50;
        assert!(state.query_tab_runtime.is_empty());

        restore_active(&mut state, false);

        assert_eq!(
            state.query_model.row_limit,
            QueryConsoleModel::default().row_limit
        );
        assert_eq!(state.query_model.row_limit, 200);
    }

    #[test]
    fn switching_tabs_clears_global_compare_and_data_quality_results() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state.compare.result =
            Some(my_dbms_ffi::cross_tenant_compare::DatabaseComparison::default());
        state.compare_open = true;
        state.overview.data_quality.open = true;

        select(&mut state, "rune-tab-2", &mut Tx::default());

        assert!(state.compare.result.is_none());
        assert!(!state.compare_open);
        assert!(!state.overview.data_quality.open);
    }

    #[test]
    fn switching_sql_tabs_preserves_the_origin_tabs_find_and_sort() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        for id in ["rune-tab-1", "rune-tab-2"] {
            let _ = state.tabs.as_mut().unwrap().select_id(id);
            state.tabs.as_mut().unwrap().active_mut().route = "sql".into();
        }
        let _ = state.tabs.as_mut().unwrap().select_id("rune-tab-1");
        state.route = Route::Sql;

        state.query_find_text.replace_text("example".to_owned());
        state.query_find_visible = true;
        state.query_find_generation = state.query_generation;
        state.query_local_sort = Some(TableSortInput {
            column: "email".into(),
            direction: TableSortDirection::Ascending,
        });
        state.query_local_sort_generation = state.query_generation;
        state.query_grid.set_local_sort_enabled(true);

        // Switching away captures tab 1's find/sort; the new tab starts clean.
        select(&mut state, "rune-tab-2", &mut Tx::default());
        assert!(state.query_find_text.text.is_empty());
        assert!(!state.query_find_visible);
        assert!(state.query_local_sort.is_none());
        assert!(!state.query_grid.local_sort_enabled());

        // Switching back restores tab 1's find/sort, not just clears it.
        select(&mut state, "rune-tab-1", &mut Tx::default());
        assert_eq!(state.route, Route::Sql);
        assert_eq!(state.query_find_text.text, "example");
        assert!(state.query_find_visible);
        assert_eq!(
            state
                .query_local_sort
                .as_ref()
                .map(|sort| sort.column.as_str()),
            Some("email")
        );
        assert!(state.query_grid.local_sort_enabled());
    }

    #[test]
    fn switching_to_blank_tab_resets_stale_connected_badge() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: String::new(),
            database_name: None,
            table_name: None,
        });
        state.set_connection_status(ConnectionStatus::Connected);
        assert_eq!(active_tab_id(&state), "rune-tab-1");

        select(&mut state, "rune-tab-2", &mut Tx::default());

        assert_eq!(state.profile, None);
        assert_eq!(state.connection_status, ConnectionStatus::Disconnected);
    }

    #[test]
    fn switching_to_different_profile_with_fresh_load_shows_connecting_then_completion_fixes_it() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        let target = state.tabs.as_ref().unwrap().tabs()[1].identity.clone();
        let previous_profile = state.profile.clone();
        state.set_connection_status(ConnectionStatus::Connected);

        reconcile_connection_status_on_switch(&mut state, previous_profile.as_ref(), &target, true);
        assert_eq!(state.connection_status, ConnectionStatus::Connecting);

        state.set_connection_status(ConnectionStatus::Connected);
        assert_eq!(state.connection_status, ConnectionStatus::Connected);
    }

    #[test]
    fn no_load_switch_does_not_leave_connecting_badge() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        let target = state.tabs.as_ref().unwrap().tabs()[1].identity.clone();
        let previous_profile = state.profile.clone();
        state.set_connection_status(ConnectionStatus::Connected);

        reconcile_connection_status_on_switch(
            &mut state,
            previous_profile.as_ref(),
            &target,
            false,
        );

        assert_eq!(state.connection_status, ConnectionStatus::Connected);
    }
    #[test]
    fn closing_a_clean_tab_skips_the_discard_confirmation() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });

        close(&mut state, "rune-tab-1", &mut Tx::default());

        assert!(state.pending_tab_close.is_none());
        assert!(state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .all(|tab| tab.id != "rune-tab-1"));
    }

    #[test]
    fn closing_a_tab_with_an_unrun_sql_draft_asks_before_discarding() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state.route = Route::Sql;
        state.query_model.editor = rune::TextEdit::new("SELECT unrun_draft");
        state.query_model.note_editor_changed();
        let before = state.tabs.as_ref().unwrap().tabs().len();

        close(&mut state, "rune-tab-1", &mut Tx::default());

        assert_eq!(
            state
                .pending_tab_close
                .as_ref()
                .map(|pending| pending.tab_id.as_str()),
            Some("rune-tab-1")
        );
        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), before);

        cancel_close(&mut state);
        assert!(state.pending_tab_close.is_none());
        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), before);

        close(&mut state, "rune-tab-1", &mut Tx::default());
        confirm_close(&mut state, &mut Tx::default());

        assert!(state.pending_tab_close.is_none());
        assert!(state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .all(|tab| tab.id != "rune-tab-1"));
    }

    #[test]
    fn mounted_close_sheet_return_keeps_the_tab() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state.route = Route::Sql;
        state.query_model.editor = rune::TextEdit::new("SELECT unrun_draft");
        state.query_model.note_editor_changed();
        close(&mut state, "rune-tab-1", &mut Tx::default());
        assert!(state.pending_tab_close.is_some());
        let before = state.tabs.as_ref().unwrap().tabs().len();
        let mut runtime = rune::Runtime::new(
            state,
            |state: &State, _cx| {
                if state.pending_tab_close.is_some() {
                    close_confirmation_view(state, &rune_kit::Kit::neutral(true))
                } else {
                    rune::el()
                }
            },
            (900.0, 620.0),
            rune::Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime.key(rune::KeyEvent {
            key: rune::Key::Enter,
            mods: rune::Mods::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.state.pending_tab_close.is_none(),
            "Return takes Cancel on a destructive sheet"
        );
        assert_eq!(runtime.state.tabs.as_ref().unwrap().tabs().len(), before);
    }

    #[test]
    fn dont_ask_again_skips_later_discard_confirmation() {
        let mut state = workspace(startup_session::SavedSessionTab {
            profile_id: "second-profile".into(),
            database_name: Some("second-db".into()),
            table_name: Some("second-table".into()),
        });
        state.route = Route::Sql;
        state.query_model.editor = rune::TextEdit::new("SELECT first_draft");
        state.query_model.note_editor_changed();
        close(&mut state, "rune-tab-1", &mut Tx::default());
        state
            .pending_tab_close
            .as_mut()
            .expect("dirty close asks")
            .dont_ask_again = true;
        confirm_close(&mut state, &mut Tx::default());
        assert!(state.skip_tab_close_confirmation);

        state.route = Route::Sql;
        state.query_model.editor = rune::TextEdit::new("SELECT second_draft");
        state.query_model.note_editor_changed();
        close(&mut state, "rune-tab-2", &mut Tx::default());

        assert!(state.pending_tab_close.is_none());
        assert!(state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .all(|tab| tab.id != "rune-tab-2"));
    }
}

#[cfg(test)]
mod session_writer_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn coalesces_pending_writes_and_flush_waits_for_latest() {
        let writer = Arc::new(SessionWriter::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (writes_tx, writes_rx) = mpsc::channel();
        let first = writes_tx.clone();
        writer.schedule(Box::new(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            first.send(1).unwrap();
        }));
        started_rx.recv().unwrap();
        for value in 2..=100 {
            let writes = writes_tx.clone();
            writer.schedule(Box::new(move || {
                writes.send(value).unwrap();
            }));
        }
        let (done_tx, done_rx) = mpsc::channel();
        let flushing = Arc::clone(&writer);
        let thread = std::thread::spawn(move || {
            flushing.flush();
            done_tx.send(()).unwrap();
        });
        assert!(done_rx.recv_timeout(Duration::from_millis(50)).is_err());
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        thread.join().unwrap();
        assert_eq!(writes_rx.try_iter().collect::<Vec<_>>(), vec![1, 100]);
    }

    #[test]
    fn panic_does_not_strand_flush_or_following_write() {
        let writer = Arc::new(SessionWriter::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        writer.schedule(Box::new(move || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            panic!("simulated failure");
        }));
        started_rx.recv().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        writer.schedule(Box::new(move || {
            done_tx.send(()).unwrap();
        }));
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        writer.flush();
    }

    #[test]
    fn shutdown_flush_gives_up_when_worker_never_signals() {
        let writer = Arc::new(SessionWriter::default());
        // The worker blocks forever on a channel nobody releases, so it never
        // reaches notify_all(). flush() must still return near the 2s deadline.
        let (_keep_alive, never_released) = mpsc::channel::<()>();
        writer.schedule(Box::new(move || {
            let _ = never_released.recv();
        }));
        let started = Instant::now();
        writer.flush();
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(2),
            "flush should wait for the save window, waited {:?}",
            waited
        );
        assert!(
            waited < Duration::from_secs(5),
            "flush must give up instead of hanging forever, waited {:?}",
            waited
        );
    }
}
